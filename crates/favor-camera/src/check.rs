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
            Ok(News::Now(n)) => s.now = Some(*n),
            Ok(News::Taken) => s.taken = Some(from.elapsed()),
            Ok(News::Saved { path, w, h, .. }) => s.saved = Some((path, from.elapsed(), w, h)),
            Ok(News::Failed(e) | News::Lost(e)) => s.failed.push(e),
            Ok(News::Faces(f)) => s.faces = s.faces.max(f.len()),
            Ok(News::Nobody(n)) => s.nobody = Some(n),
            Ok(News::Filming(_) | News::Code(_)) | Err(_) => {}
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
        let mut set = Settings { raw: true, ..Settings::default() };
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
                    let kb = |e: &str| std::fs::metadata(p.with_extension(e)).map_or(0, |m| m.len() / 1024);
                    println!("saved after {t:?}, {w}x{h}, jpg {} KB, dng {} KB, brightness {:.0?}", kb("jpg"), kb("dng"), image::open(p).map(|i| *i.thumbnail_exact(1, 1).to_luma8().get_pixel(0, 0)));
                }
                None => println!("not saved {:?}", a.failed),
            }
        }
        (set.mode, set.flash) = (Mode::Video, Flash::Off);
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
