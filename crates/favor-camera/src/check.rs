//! `favor-camera check`: every camera at work without a window, in numbers. The photos and films
//! go into a folder of their own and are removed at once.

use crate::camera;
use crate::mind::Cutout;
use crate::session::{Flash, Mode, News, Now, Order, Picture, Session, Settings};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Seen {
    pictures: u32,
    light: f32,
    /// Average red, green and blue of the finder.
    colour: [f32; 3],
    now: Option<Now>,
    taken: Option<Duration>,
    saved: Option<(std::path::PathBuf, Duration, u32, u32)>,
    failed: Vec<String>,
    /// Most faces at once, and whether a portrait lacks a person.
    faces: usize,
    nobody: Option<bool>,
    /// How often the lens set out to look, and how far it went in all.
    searches: u32,
    way: f32,
    /// The thing that is followed.
    held: Option<([f32; 4], bool)>,
}

fn watch(rx: &Receiver<News>, most: Duration, until: impl Fn(&Seen) -> bool) -> Seen {
    let from = Instant::now();
    let mut s = Seen::default();
    while from.elapsed() < most && !until(&s) {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(News::Picture(p)) => {
                s.pictures += 1;
                if let Picture::Pixels { rgba, .. } = p {
                    let n = rgba.len() / 4 / 101 + 1;
                    s.colour = std::array::from_fn(|i| rgba.chunks_exact(4).step_by(101).map(|p| p[i] as f32).sum::<f32>() / n as f32);
                    s.light = s.colour[1];
                }
            }
            Ok(News::Now(n)) => {
                if let Some(o) = &s.now {
                    s.searches += (n.searching && !o.searching) as u32;
                    s.way += n.lens.zip(o.lens).map_or(0.0, |(a, b)| (a - b).abs());
                }
                s.now = Some(*n)
            }
            Ok(News::Taken) => s.taken = Some(from.elapsed()),
            Ok(News::Saved { path, w, h, .. }) => s.saved = Some((path, from.elapsed(), w, h)),
            Ok(News::Failed(e) | News::Lost(e)) => s.failed.push(e),
            Ok(News::Faces(f)) => s.faces = s.faces.max(f.len()),
            Ok(News::Nobody(n)) => s.nobody = Some(n),
            Ok(News::Held(h)) => s.held = h,
            Ok(News::Filming(_) | News::Code(_) | News::Fed(..)) | Err(_) => {}
        }
    }
    s
}

/// How many pictures, how many packets of sound how many seconds and what size a film has.
fn film(p: &Path) -> Option<(u32, u32, f32, u32, u32)> {
    let f = std::fs::read(p).ok()?;
    let moov = f.windows(4).rposition(|w| w == b"mvhd")?;
    let at = |i: usize| Some(u32::from_be_bytes(f.get(i..i + 4)?.try_into().ok()?));
    let counts: Vec<u32> = f[moov..].windows(4).enumerate().filter(|(_, w)| *w == b"stsz").filter_map(|(i, _)| at(moov + i + 12)).collect();
    let size = moov + f[moov..].windows(4).position(|w| w == b"avc1")? + 28;
    let size = at(size)?;
    Some((*counts.first()?, counts.get(1).copied().unwrap_or(0), at(moov + 20)? as f32 / 1000.0, size >> 16, size & 0xffff))
}

pub fn run(which: Option<&str>) {
    let home = std::env::temp_dir().join(format!("favor-camera-check-{}", std::process::id()));
    // Set before any other thread runs.
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", home.join("none"));
    let (tx, rx) = channel();
    let s = Session::start(None, move |n| {
        let _ = tx.send(n);
    });
    for c in camera::all().into_iter().filter(|c| which.is_none_or(|w| c.name.contains(w) || c.id.contains(w))) {
        println!("\n{} | {:?}", c.name, c.side);
        let name = c.name.clone();
        // `CAMERA_CARD=1`: the video card alone, for a comparison.
        let mut set = Settings { raw: std::env::var_os("CAMERA_CARD").is_some(), ..Settings::default() };
        s.send(Order::Size(1280, 960));
        s.send(Order::Set(Box::new(set.clone())));
        s.send(Order::Open(Box::new(c)));
        let a = watch(&rx, Duration::from_secs(5), |s| s.pictures > 0 || !s.failed.is_empty());
        println!("  first picture: {} {:?}", a.pictures, a.failed);
        if a.pictures == 0 {
            continue;
        }
        let a = watch(&rx, Duration::from_secs(4), |_| false);
        println!("  finder: {:.1} pictures a second, brightness {:.0}, colour {:.0?} {:?}", a.pictures as f32 / 4.0, a.light, a.colour, a.failed);
        println!("  faces: {}", a.faces);
        if let Some(n) = &a.now {
            println!("  made by {}", if n.chip { "the chip" } else { "the video card" });
            println!("  light {:?} gain {:.2}, {:.0} K, lens {:?} searching {}, camera {:.1} fps, dark {}", n.time, n.gain, n.kelvin, n.lens, n.searching, n.fps, n.dark);
        }
        let mut ways = vec![(Mode::Photo, Flash::Off), (Mode::Night, Flash::Off)];
        if a.now.as_ref().is_some_and(|n| n.lamp) {
            set.flash = Flash::Torch;
            s.send(Order::Set(Box::new(set.clone())));
            let a = watch(&rx, Duration::from_secs(2), |_| false);
            println!("  lamp: colour of the finder {:.0?}, {:?}", a.colour, a.now.map(|n| (n.time, n.gain, n.kelvin)));
            ways.push((Mode::Photo, Flash::On));
        }
        if Cutout::there() {
            set.mode = Mode::Portrait;
            s.send(Order::Set(Box::new(set.clone())));
            let a = watch(&rx, Duration::from_secs(4), |_| false);
            println!("  portrait: {:.1} pictures a second, nobody there: {:?} {:?}", a.pictures as f32 / 4.0, a.nobody, a.failed);
            ways.push((Mode::Portrait, Flash::Off));
        }
        for (mode, flash) in ways {
            (set.mode, set.flash) = (mode, flash);
            s.send(Order::Set(Box::new(set.clone())));
            // The light may have been another a moment ago.
            watch(&rx, Duration::from_millis(1500), |_| false);
            s.send(Order::Shoot);
            let a = watch(&rx, Duration::from_secs(40), |s| s.saved.is_some() || !s.failed.is_empty());
            print!("  {mode:?}, flash {flash:?}: frames taken after {:?}, ", a.taken);
            match &a.saved {
                Some((p, t, w, h)) => {
                    // For a look at them afterwards.
                    if let Some(to) = std::env::var_os("CAMERA_PICTURES") {
                        let _ = std::fs::copy(p, Path::new(&to).join(format!("{name}-{mode:?}-{flash:?}.jpg")));
                    }
                    let kb = |e: &str| std::fs::metadata(p.with_extension(e)).map_or(0, |m| m.len() / 1024);
                    println!("saved after {t:?}, {w}x{h}, jpg {} KB, dng {} KB, brightness {:.0?}", kb("jpg"), kb("dng"), image::open(p).map(|i| *i.thumbnail_exact(1, 1).to_luma8().get_pixel(0, 0)));
                }
                None => println!("not saved {:?}", a.failed),
            }
        }
        // Everything the sensor saw: then the chip does not help.
        (set.mode, set.flash, set.raw) = (Mode::Photo, Flash::Off, true);
        s.send(Order::Set(Box::new(set.clone())));
        let a = watch(&rx, Duration::from_millis(2500), |_| false);
        s.send(Order::Shoot);
        let b = watch(&rx, Duration::from_secs(20), |s| s.saved.is_some() || !s.failed.is_empty());
        println!("  with raw: by the chip {:?}, dng {} KB {:?}{:?}", a.now.map(|n| n.chip), b.saved.map_or(0, |s| std::fs::metadata(s.0.with_extension("dng")).map_or(0, |m| m.len() / 1024)), a.failed, b.failed);
        (set.mode, set.raw) = (Mode::Video, false);
        s.send(Order::Set(Box::new(set)));
        let a = watch(&rx, Duration::from_secs(1), |_| false);
        if !a.failed.is_empty() {
            println!("  video mode: {:?}", a.failed);
        }
        s.send(Order::Film(true));
        let a = watch(&rx, Duration::from_secs(4), |_| false);
        let shown = a.pictures as f32 / 4.0;
        s.send(Order::Film(false));
        let b = watch(&rx, Duration::from_secs(10), |s| s.saved.is_some() || !s.failed.is_empty());
        match &b.saved {
            Some((p, ..)) => println!("  film: finder {shown:.1} a second, (pictures, sound, seconds, size) {:?}, {} KB {:?}", film(p), std::fs::metadata(p).map_or(0, |m| m.len() / 1024), a.failed),
            None => println!("  film: not saved {:?} {:?}", a.failed, b.failed),
        }
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&home);
}

/// `favor-camera focus [camera] [seconds]`: how calm the lens is, and whether a thing in the middle
/// is followed.
pub fn focus(which: Option<&str>, seconds: u64) {
    let (tx, rx) = channel();
    let s = Session::start(None, move |n| {
        let _ = tx.send(n);
    });
    for c in camera::all().into_iter().filter(|c| which.is_none_or(|w| c.name.contains(w) || c.id.contains(w))) {
        println!("\n{} | {:?}", c.name, c.side);
        s.send(Order::Size(1280, 960));
        s.send(Order::Set(Box::new(Settings { raw: std::env::var_os("CAMERA_CARD").is_some(), ..Settings::default() })));
        s.send(Order::Open(Box::new(c)));
        let a = watch(&rx, Duration::from_secs(4), |s| s.now.as_ref().is_some_and(|n| n.lens.is_none() && !n.searching) && s.pictures > 60);
        let Some(n) = a.now else {
            println!("  no pictures {:?}", a.failed);
            continue;
        };
        println!("  made by {}, {:.1} fps, lens {:?} after {} searches", if n.chip { "the chip" } else { "the video card" }, n.fps, n.lens, a.searches);
        let a = watch(&rx, Duration::from_secs(seconds), |_| false);
        println!("  left alone for {seconds} s: {} searches, the lens went {:.2} of its way, now {:?}, light {:?}", a.searches, a.way, a.now.as_ref().and_then(|n| n.lens), a.now.as_ref().map(|n| (n.time, n.gain)));
        if a.now.as_ref().is_some_and(|n| n.dark && n.lamp) {
            s.send(Order::Set(Box::new(Settings { flash: Flash::Torch, ..Settings::default() })));
            watch(&rx, Duration::from_secs(2), |_| false);
        }
        s.send(Order::Touch(Some([0.5, 0.5])));
        let a = watch(&rx, Duration::from_secs(4), |_| false);
        println!("  pointed at the middle: {} searches, lens {:?}, held {:?}, {} pictures in 4 s, machine vision {:?} ms, thing {:?}", a.searches, a.now.as_ref().and_then(|n| n.lens), a.held, a.pictures, a.now.as_ref().and_then(|n| n.vision), a.now.as_ref().and_then(|n| n.thing));
    }
}

/// `favor-camera vision [name]`: the frames of each camera through the machine-vision block, whatever
/// is in front of it: how long it takes and how much of the picture it says moved.
pub fn vision(which: Option<&str>) {
    for c in camera::all().into_iter().filter(|c| which.is_none_or(|w| c.name.contains(w) || c.id.contains(w))) {
        let camera::Kind::Sensor { modes, .. } = &c.kind else { continue };
        println!("\n{} | {:?}", c.name, c.side);
        let m = modes[0];
        let r = (|| -> std::io::Result<()> {
            let mut run = camera::SensorRun::start_made(&c, m, 6, (m.width, m.height), [2.0, 1.6])?;
            run.expose(Duration::from_millis(30), 32.0);
            let l = run.stream.layout;
            let t = Instant::now();
            let Some(mut flow) = crate::hw::eva::Flow::open(l) else {
                println!("  {}x{}: no block for it", l.width, l.height);
                return Ok(());
            };
            let opened = t.elapsed();
            let (mut n, mut took, mut most, mut told, mut far) = (0u32, Duration::ZERO, Duration::ZERO, 0, 0f32);
            let from = Instant::now();
            while n < 60 && from.elapsed() < Duration::from_secs(4) {
                let Some(f) = run.stream.next(Duration::from_secs(1))? else { break };
                let t = Instant::now();
                let dma = run.stream.dma(f.index).ok_or(std::io::ErrorKind::Unsupported)?;
                if flow.next(f.index, dma)? {
                    if let Some((d, _)) = flow.went([0.5, 0.5], 0.3) {
                        told += 1;
                        far = far.max(d[0].hypot(d[1]));
                    }
                }
                let t = t.elapsed();
                (n, took, most) = (n + 1, took + t, most.max(t));
                run.stream.give_back(f.index)?;
            }
            println!("  {}x{}, stride {}: opened in {opened:.1?}, {n} frames at {:.1} a second, {:.1?} each, {most:.1?} at most; the middle moved together in {told}, by {:.1}% at most", l.width, l.height, l.stride, n as f32 / from.elapsed().as_secs_f32(), took / n.max(1), far * 100.0);
            Ok(())
        })();
        if let Err(e) = r {
            println!("  {e}");
        }
    }
}

/// `favor-camera bench`: what the finder costs the video card, without any camera.
pub fn bench() -> Result<(), String> {
    let mut isp = crate::isp::Isp::new(crate::gl::Gl::new(None)?, crate::tuning::Tuning::default())?;
    println!("{}", isp.gl.name());
    for (what, (w, h), to) in [("back", (4096, 3072), (1080, 1440)), ("front", (3264, 2448), (1080, 1440)), ("face", (3264, 2448), (720, 960))] {
        let all = isp.bench(w, h, to, 20)?;
        println!("{what} {w}x{h} to {}x{}: {}", to.0, to.1, all.iter().map(|(n, t)| format!("{n} {t:.1}")).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

/// `favor-camera portrait <picture> <result> [softness]`: a picture as the portrait mode makes it.
pub fn portrait(from: &str, to: &str, blur: f32) -> Result<(), String> {
    use crate::{depth::Depth, gl::{Gl, Store}, mind};
    let i = image::open(from).map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = i.dimensions();
    let gl = Gl::new(None)?;
    let photo = gl.deep(w, h, Store::Rgba8)?;
    gl.put(&photo, i.as_raw());
    gl.copies(&photo);
    let mut d = Depth::new(&gl)?;
    let k = mind::FACE_SIDE as f32 / w.max(h) as f32;
    let small = d.small(&gl, &photo, (w as f32 * k) as u32, (h as f32 * k) as u32)?;
    let faces = mind::Faces::new()?;
    for _ in 0..3 {
        let t = Instant::now();
        let f = faces.find(&small)?;
        println!("faces in {:?}: {f:.3?}", t.elapsed());
    }
    for (photo_, short) in [(false, 256), (true, 512)] {
        let c = Cutout::load(photo_)?;
        let (sw, sh) = Cutout::size(w, h, short);
        let small = d.small(&gl, &photo, sw, sh)?;
        let mut m = Vec::new();
        for _ in 0..3 {
            let t = Instant::now();
            m = c.find(&small)?;
            println!("people at {sw}x{sh} in {:?}: {:.3} of the picture", t.elapsed(), mind::share(&m));
        }
        d.person(&gl, Some(&mind::with_mask(&small, &m)))?;
    }
    let out = gl.texture(w, h, Store::Rgba8, None)?;
    let t = Instant::now();
    d.draw(&gl, &photo, &out, blur, true)?;
    let px = gl.read(&out, 0, 0, w, h);
    println!("background in {:?}", t.elapsed());
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    image::RgbImage::from_raw(w, h, rgb).ok_or("size")?.save(to).map_err(|e| e.to_string())
}

/// The time this process has used of the processor.
fn work() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a plain call that fills `t`.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// A finished frame of a chip (NV12, full range of BT.601) as red, green and blue.
fn colours(d: &[u8], l: crate::hw::v4l::Layout) -> Vec<u8> {
    let (w, h, s) = (l.width as usize, l.height as usize, l.stride as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let c = s * h + y / 2 * s + x / 2 * 2;
            let (v, cb, cr) = (d[y * s + x] as f32, d[c] as f32 - 128.0, d[c + 1] as f32 - 128.0);
            out.extend([v + 1.402 * cr, v - 0.344 * cb - 0.714 * cr, v + 1.772 * cb].map(|v| v.round().clamp(0.0, 255.0) as u8));
        }
    }
    out
}

/// `favor-camera compare <folder>`: the same scene made by the video card and by the chip itself,
/// where it can, as two pictures and in numbers.
pub fn compare(to: &Path) -> Result<(), String> {
    use crate::camera::{Kind, SensorRun};
    use crate::control::{Exposure, Meter, Program, Stats, White};
    use crate::gl::Store;
    use crate::isp::{Light, Look, View};
    use crate::tuning::Tuning;
    let bad = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(to).map_err(bad)?;
    let mut isp = crate::isp::Isp::new(crate::gl::Gl::new(None)?, Tuning::default())?;
    for cam in camera::all() {
        let Kind::Sensor { modes, .. } = &cam.kind else { continue };
        let m = modes[0];
        let size = (m.width / 2 & !15, m.height / 2 & !1);
        println!("{} {}x{} to {}x{}", cam.id, m.width, m.height, size.0, size.1);
        let t = Tuning::of(&cam.name);
        isp.change(t.clone());
        let mut run = SensorRun::start(&cam, m, 6).map_err(bad)?;
        let lens = run.lens().map(|r| t.lens.unwrap_or([r.min, r.max])[0]);
        lens.map(|at| run.focus(at));
        let (mut meter, mut white) = (Meter::default(), White::default());
        let mut e = Exposure { time: Duration::from_millis(10), gain: 2.0, after: 1.0 };
        (e.time, e.gain) = run.expose(e.time, e.gain);
        meter.given(e);
        let mut light = Light { white: t.gains(5000.0), kelvin: 5000.0, gain: 1.0, noise: crate::sim::noise_at(&t, 2.0) };
        let out = isp.gl.texture(size.0, size.1, Store::Rgba8, None)?;
        let mut px = Vec::new();
        let (mut n, mut spent, mut from) = (0u32, Duration::ZERO, Instant::now());
        for i in 0..100 {
            let Some(f) = run.stream.next(Duration::from_secs(2)).map_err(bad)? else { return Err("no frames".into()) };
            if i < 40 {
                // Until the light and the colours are found.
                let s = Stats::of(run.stream.data(f.index), run.stream.layout, run.raw, t.black);
                (light.white, light.kelvin) = white.next(&s, &t, meter.shown().map_or(1.0, |e| e.indoors()));
                let lim = run.limits();
                let p = Program { time: (lim.exposure.0, Duration::from_millis(33)), steady: Duration::from_millis(33), gain: lim.gain.1, blink: Duration::from_millis(10) };
                e = meter.next(&s, light.white, &p, 0.0, None);
                let whole = e.whole();
                (e.time, e.gain) = run.expose(e.time, e.gain);
                e.after = (whole / e.sensor()).clamp(1.0, 15.0);
                meter.given(e);
                (light.gain, light.noise) = (e.after, crate::sim::noise_at(&t, e.gain));
            } else if i >= 50 {
                if n == 0 {
                    (spent, from) = (work(), Instant::now());
                }
                n += 1;
                isp.take(run.stream.data(f.index), run.stream.layout, run.raw, run.raw.bayer, light.noise, 0.0)?;
                isp.view(&out, &View::default(), &Look::default(), &light)?;
                px = isp.gl.read(&out, 0, 0, out.w, out.h);
            }
            run.stream.give_back(f.index).map_err(bad)?;
        }
        println!("  light {:?}, gain {:.1}, after {:.2}, {:.0} K", e.time, e.gain, e.after, light.kelvin);
        println!("  video card: {:.1} a second, processor {:.1} ms each", n as f32 / from.elapsed().as_secs_f32(), (work() - spent).as_secs_f32() * 1000.0 / n as f32);
        isp.gl.free(out);
        drop(run);
        let one: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut run = match SensorRun::start_made(&cam, m, 6, size, light.white) {
            Ok(r) => r,
            Err(e) => {
                println!("  chip: {e}");
                continue;
            }
        };
        lens.map(|at| run.focus(at));
        run.expose(e.time, e.gain);
        run.paint(light.white, light.gain, t.matrix(light.kelvin)).map_err(bad)?;
        let l = run.stream.layout;
        let mut last = Vec::new();
        let (mut n, mut damaged) = (0u32, 0u32);
        for i in 0..70 {
            let Some(f) = run.stream.next(Duration::from_secs(2)).map_err(bad)? else { return Err("the chip gives no frames".into()) };
            if i == 20 {
                (spent, from) = (work(), Instant::now());
            }
            damaged += f.damaged as u32;
            n += (i >= 20) as u32;
            last.clear();
            last.extend_from_slice(run.stream.data(f.index));
            run.stream.give_back(f.index).map_err(bad)?;
        }
        println!("  chip: {}x{} stride {}, {:.1} a second, processor {:.1} ms each, damaged {damaged}", l.width, l.height, l.stride, n as f32 / from.elapsed().as_secs_f32(), (work() - spent).as_secs_f32() * 1000.0 / n as f32);
        let two = colours(&last, l);
        for (what, px) in [("video-card", one), ("chip", two)] {
            let mean: [f32; 3] = std::array::from_fn(|i| px.iter().skip(i).step_by(303).map(|v| *v as f32).sum::<f32>() / (px.len() as f32 / 303.0));
            println!("  {what}: average {mean:.0?}");
            image::RgbImage::from_raw(size.0, size.1, px).ok_or("size")?.save(to.join(format!("{}-{what}.jpg", cam.name))).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_of_a_chip_becomes_red_green_and_blue() {
        let l = crate::hw::v4l::Layout { width: 2, height: 2, stride: 4, format: 0 };
        // Two rows of brightness with a gap, one of colour: a pure red.
        let px = colours(&[76, 76, 0, 0, 76, 76, 0, 0, 85, 255, 0, 0], l);
        assert_eq!(px.len(), 12);
        assert!(px[0] > 250 && px[1] < 5 && px[2] < 5, "{px:?}");
    }
}
