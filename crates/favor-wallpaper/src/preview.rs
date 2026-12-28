//! Compiles every wallpaper shader on the local GPU (surfaceless EGL on a render node) and
//! writes 1920x1200 PNG previews for desktop and lock-screen transition stages:
//! `<kind>-desktop.png`, `<kind>-lock-25.png`, `<kind>-lock-50.png`, `<kind>-lock-75.png`,
//! `<kind>-locked.png`.
//!
//! Usage: `favor-wallpaper-preview [out-dir] [/dev/dri/renderD128]`
//! Default `out-dir` is `<repo>/docs/wallpapers`.

use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::Fourcc;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::{ffi, GlesRenderer, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer};
use smithay::utils::{DeviceFd, Rectangle, Size, Transform};
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::Instant;
use favor_wallpaper::adaptive::{AdaptivePrograms, AdaptiveShading, Way};
use favor_wallpaper::{accent_from_rgb, Kind, Params, ACCENT_UNIFORM, UNIFORMS};

const DEFAULT_WIDTH: i32 = 1920;
const DEFAULT_HEIGHT: i32 = 1200;
const ACCENT_PREVIEW_WIDTH: i32 = 1280;
const ACCENT_PREVIEW_HEIGHT: i32 = 800;
const PREVIEW_TIME_SECS: f32 = 37.0;

const ACCENTS: [(&str, u32); 7] = [
    ("ocean", 0x38BDF8),
    ("violet", 0xA78BFA),
    ("emerald", 0x34D399),
    ("coral", 0xFB7185),
    ("amber", 0xFBBF24),
    ("graphite", 0x94A3B8),
    ("black", 0xCBD2DC),
];

const LOCK_STAGES: [(&str, f32); 5] = [
    ("desktop", 0.0),
    ("lock-25", 0.25),
    ("lock-50", 0.50),
    ("lock-75", 0.75),
    ("locked", 1.0),
];

fn uniform_names() -> Vec<UniformName<'static>> {
    let mut names: Vec<UniformName<'static>> = UNIFORMS
        .iter()
        .map(|n| UniformName::new(*n, UniformType::_1f))
        .collect();
    names.push(UniformName::new(ACCENT_UNIFORM, UniformType::_3f));
    names.push(UniformName::new("u_audio", UniformType::_4f));
    names.push(UniformName::new("u_beats", UniformType::_4f));
    names
}

fn build_uniforms(p: &Params) -> Vec<Uniform<'static>> {
    let values = p.uniform_values();
    let mut uniforms: Vec<Uniform<'static>> = UNIFORMS
        .iter()
        .zip(values)
        .map(|(n, v)| Uniform::new(*n, v))
        .collect();
    uniforms.push(Uniform::new(ACCENT_UNIFORM, p.accent));
    uniforms
}

fn default_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("docs")
        .join("wallpapers")
}

fn create_renderer(node: &str) -> Result<(GbmDevice<DrmDeviceFd>, GlesRenderer), Box<dyn std::error::Error>> {
    let file = OpenOptions::new().read(true).write(true).open(node)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd)?;
    // SAFETY: the caller holds `gbm` alive for the entire lifetime of `GlesRenderer`.
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    // SAFETY: the context was just created for this thread and is used only here.
    let renderer = unsafe { GlesRenderer::new(context)? };
    Ok((gbm, renderer))
}

fn gl_renderer_name(renderer: &mut GlesRenderer) -> String {
    renderer
        .with_context(|gl| {
            // SAFETY: current GL context is active inside `with_context`.
            unsafe {
                let ptr = gl.GetString(ffi::RENDERER) as *const std::ffi::c_char;
                if ptr.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            }
        })
        .unwrap_or_else(|_| "unknown".to_string())
}

type BenchRow = (Kind, f64, f64);

fn bench_shaders(
    node: &str,
    w: i32,
    h: i32,
    frames: usize,
) -> Result<Vec<BenchRow>, Box<dyn std::error::Error>> {
    let (_gbm, mut renderer) = create_renderer(node)?;
    let gpu_name = gl_renderer_name(&mut renderer);
    println!("GPU: {gpu_name} | Resolution: {w}x{h} | Frames/kind: {frames}");

    let names = uniform_names();

    let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, Size::from((w, h)))?;
    let mut results = Vec::with_capacity(Kind::ALL.len());
    let warmup = 6usize;

    for kind in Kind::ALL {
        let program = renderer
            .compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;

        let measure_lock = |renderer: &mut GlesRenderer, tex: &mut GlesTexture, lock: f32| -> Result<f64, Box<dyn std::error::Error>> {
            let mut fb = renderer.bind(tex)?;
            for i in 0..warmup {
                let p = Params {
                    time: PREVIEW_TIME_SECS + i as f32 * 0.033,
                    lock,
                    dark: true,
                    ..Params::default()
                };
                let uniforms = build_uniforms(&p);
                let mut frame = renderer.render(&mut fb, Size::from((w, h)), Transform::Normal)?;
                frame.render_pixel_shader_to(
                    &program,
                    Rectangle::from_size(Size::from((w as f64, h as f64))),
                    Rectangle::from_size(Size::from((w, h))),
                    Size::from((w, h)),
                    None,
                    1.0,
                    &uniforms,
                )?;
                let _ = frame.finish()?;
            }
            drop(fb);
            let _ = renderer.with_context(|gl| {
                // SAFETY: current GL context is active inside `with_context`.
                unsafe { gl.Finish(); }
            });

            let start = Instant::now();
            let mut fb = renderer.bind(tex)?;
            for i in 0..frames {
                let p = Params {
                    time: PREVIEW_TIME_SECS + (warmup + i) as f32 * 0.033,
                    lock,
                    dark: true,
                    ..Params::default()
                };
                let uniforms = build_uniforms(&p);
                let mut frame = renderer.render(&mut fb, Size::from((w, h)), Transform::Normal)?;
                frame.render_pixel_shader_to(
                    &program,
                    Rectangle::from_size(Size::from((w as f64, h as f64))),
                    Rectangle::from_size(Size::from((w, h))),
                    Size::from((w, h)),
                    None,
                    1.0,
                    &uniforms,
                )?;
                let _ = frame.finish()?;
            }
            drop(fb);
            let _ = renderer.with_context(|gl| {
                // SAFETY: current GL context is active inside `with_context`.
                unsafe { gl.Finish(); }
            });
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            Ok(elapsed_ms / frames as f64)
        };

        let desktop_ms = measure_lock(&mut renderer, &mut tex, 0.0)?;
        let locked_ms = measure_lock(&mut renderer, &mut tex, 1.0)?;
        println!("{:<10}  desktop: {:6.2} ms  |  locked: {:6.2} ms", kind.key(), desktop_ms, locked_ms);
        results.push((kind, desktop_ms, locked_ms));
    }
    Ok(results)
}

fn render_previews(out: &Path, node: &str, w: i32, h: i32) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    let (_gbm, mut renderer) = create_renderer(node)?;

    let names = uniform_names();
    let mut written = 0usize;

    for kind in Kind::ALL {
        // `WP_ONLY=<kind>`: just that one (while working on a shader).
        if std::env::var("WP_ONLY").is_ok_and(|o| o != kind.key()) {
            continue;
        }
        let program = renderer
            .compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;

        // Lock stages, then the overview and app-menu looks (dark and light), and the light
        // desktop.
        let views = [("overview", 1.0, 0.0, true), ("menu", 0.0, 1.0, true), ("overview-light", 1.0, 0.0, false), ("menu-light", 0.0, 1.0, false), ("desktop-light", 0.0, 0.0, false)];
        let stages = LOCK_STAGES
            .iter()
            .map(|&(s, l)| (s, l, 0.0, 0.0, true))
            .chain(views.iter().map(|&(s, o, m, d)| (s, 0.0, o, m, d)));
        for (suffix, lock, overview, menu, dark) in stages {
            let p = Params {
                time: PREVIEW_TIME_SECS,
                lock,
                overview,
                menu,
                dark,
                ..Params::default()
            };
            let uniforms = build_uniforms(&p);
            let mut tex: GlesTexture =
                renderer.create_buffer(Fourcc::Abgr8888, Size::from((w, h)))?;
            let mapping = {
                let mut fb = renderer.bind(&mut tex)?;
                {
                    let mut frame = renderer.render(&mut fb, Size::from((w, h)), Transform::Normal)?;
                    frame.render_pixel_shader_to(
                        &program,
                        Rectangle::from_size(Size::from((w as f64, h as f64))),
                        Rectangle::from_size(Size::from((w, h))),
                        Size::from((w, h)),
                        None,
                        1.0,
                        &uniforms,
                    )?;
                    let sync = frame.finish()?;
                    let _ = sync.wait();
                }
                renderer.copy_framebuffer(
                    &fb,
                    Rectangle::from_size(Size::from((w, h))),
                    Fourcc::Abgr8888,
                )?
            };
            let data = renderer.map_texture(&mapping)?;
            let img = image::RgbaImage::from_raw(w as u32, h as u32, data.to_vec())
                .ok_or("bad buffer")?;
            let name = out.join(format!("{}-{suffix}.png", kind.key()));
            img.save(&name)?;
            println!("{}", name.display());
            written += 1;
        }
    }
    Ok(written)
}

fn render_accent_previews(out: &Path, node: &str, w: i32, h: i32) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    let (_gbm, mut renderer) = create_renderer(node)?;

    let names = uniform_names();
    let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, Size::from((w, h)))?;
    let mut written = 0usize;

    for kind in Kind::ALL {
        if std::env::var("WP_ONLY").is_ok_and(|o| o != kind.key()) {
            continue;
        }
        let program = renderer
            .compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;

        for (accent_key, rgb) in ACCENTS {
            let p = Params {
                time: PREVIEW_TIME_SECS,
                lock: 0.0,
                dark: true,
                accent: accent_from_rgb(rgb),
                ..Params::default()
            };
            let uniforms = build_uniforms(&p);
            let mapping = {
                let mut fb = renderer.bind(&mut tex)?;
                {
                    let mut frame = renderer.render(&mut fb, Size::from((w, h)), Transform::Normal)?;
                    frame.render_pixel_shader_to(
                        &program,
                        Rectangle::from_size(Size::from((w as f64, h as f64))),
                        Rectangle::from_size(Size::from((w, h))),
                        Size::from((w, h)),
                        None,
                        1.0,
                        &uniforms,
                    )?;
                    let sync = frame.finish()?;
                    let _ = sync.wait();
                }
                renderer.copy_framebuffer(
                    &fb,
                    Rectangle::from_size(Size::from((w, h))),
                    Fourcc::Abgr8888,
                )?
            };
            let data = renderer.map_texture(&mapping)?;
            let img = image::RgbaImage::from_raw(w as u32, h as u32, data.to_vec())
                .ok_or("bad buffer")?;
            let name = out.join(format!("{}-{accent_key}.png", kind.key()));
            img.save(&name)?;
            written += 1;
        }
    }
    Ok(written)
}

fn read_pixels(r: &mut GlesRenderer, tex: &mut GlesTexture, w: i32, h: i32) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let fb = r.bind(tex)?;
    let m = r.copy_framebuffer(&fb, Rectangle::from_size(Size::from((w, h))), Fourcc::Abgr8888)?;
    Ok(r.map_texture(&m)?.to_vec())
}

/// Peak signal-to-noise ratio (dB) of two RGBA pictures.
fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(x, y)| u64::from(x.abs_diff(*y)).pow(2)).sum();
    let mse = sum as f64 / (a.len() as f64 * 0.75);
    if mse <= 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() }
}

/// GPU time (ms) this process has used so far, by the kernel's own count: unlike the clock on the
/// wall it leaves out what other programs draw meanwhile. `None` where the driver does not tell.
fn gpu_busy_ms() -> Option<f64> {
    let mut clients = std::collections::HashMap::new();
    for entry in std::fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        let info = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let field = |name: &str| info.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_owned());
        let busy = field("drm-engine-render:").and_then(|v| v.split(' ').next()?.parse::<f64>().ok());
        if let (Some(id), Some(ns)) = (field("drm-client-id:"), busy) {
            clients.insert(id, ns);
        }
    }
    (!clients.is_empty()).then(|| clients.values().sum::<f64>() / 1e6)
}

/// Cost and likeness of the compositor's adaptive frames next to the full render, per wallpaper:
/// `--adaptive [node] [frames] [out-dir]`; `WP_LOCK`, `WP_OVERVIEW`, `WP_LIGHT`, `WP_BASS` set the
/// scene, `WP_MOVING=1` compares frames while the lock or overview look is coming in.
fn bench_adaptive(node: &str, w: i32, h: i32, frames: usize, out: Option<&Path>) -> Result<(), Box<dyn std::error::Error>> {
    let (_gbm, mut r) = create_renderer(node)?;
    println!("GPU: {} | {w}x{h}", gl_renderer_name(&mut r));
    let names = uniform_names();
    let var = |n: &str| std::env::var(n).ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
    let (lock, light, bass) = (var("WP_LOCK"), var("WP_LIGHT") > 0.5, var("WP_BASS"));
    let (overview, moving) = (var("WP_OVERVIEW"), var("WP_MOVING") > 0.5);
    for kind in Kind::ALL {
        if std::env::var("WP_ONLY").is_ok_and(|o| o != kind.key()) {
            continue;
        }
        let program = r.compile_custom_pixel_shader(kind.shader(), &names)?;
        let programs = AdaptivePrograms::compile(&mut r, kind, &names)?;
        let uniforms = |i: usize| {
            let time = PREVIEW_TIME_SECS + i as f32 / 30.0;
            // The measured stretch may cross a whole lock or overview transition.
            let step = (i as f32 - 15.0).clamp(0.0, 24.0) / 24.0;
            let at = |to: f32| if moving { to * step } else { to };
            let (lock, overview) = (at(lock), at(overview));
            let mut u = build_uniforms(&Params { time, lock, overview, dark: !light, ..Params::default() });
            u.push(Uniform::new("u_audio", [bass, bass, bass * 0.8, bass * 0.6]));
            let beat = if bass > 0.0 { (i % 15) as f32 / 30.0 } else { 99.0 };
            u.push(Uniform::new("u_beats", [beat, 99.0, 99.0, 99.0]));
            u
        };
        let size = Size::from((w, h));
        let buf = Size::from((w, h));
        let mut shading = AdaptiveShading::new(&mut r, size)?;
        let mut exact: GlesTexture = r.create_buffer(Fourcc::Abgr8888, buf)?;
        let mut cheap: GlesTexture = r.create_buffer(Fourcc::Abgr8888, buf)?;
        let full = |r: &mut GlesRenderer, tex: &mut GlesTexture, i: usize| -> Result<(), Box<dyn std::error::Error>> {
            let mut fb = r.bind(tex)?;
            let mut frame = r.render(&mut fb, size, Transform::Normal)?;
            frame.render_pixel_shader_to(&program, Rectangle::from_size(buf.to_f64()), Rectangle::from_size(size), buf, None, 1.0, &uniforms(i))?;
            let _ = frame.finish()?;
            Ok(())
        };
        let finish = |r: &mut GlesRenderer| {
            // SAFETY: the context is current inside `with_context`.
            let _ = r.with_context(|gl| unsafe { gl.Finish() });
        };
        let mut ms;
        // The likeness is looked at for `WP_WAY` (0 to 3).
        let looked = Way::ALL[(var("WP_WAY") as usize).min(Way::ALL.len() - 1)];
        // The ways take turns, the best round of each counts: other programs use the GPU too.
        const ROUNDS: usize = 6;
        ms = [f64::MAX; 1 + Way::ALL.len()];
        for round in 0..ROUNDS {
            for (k, ms) in ms.iter_mut().enumerate() {
                let mut draw = |r: &mut GlesRenderer, i: usize| match k {
                    0 => full(r, &mut exact, i),
                    _ => Ok(shading.render(r, Way::ALL[k - 1], &program, &programs, &uniforms(i), &mut cheap)?),
                };
                // Let the GPU clock up first, and the detail map settle.
                let warm = if round == 0 { 40 } else { 10 };
                for i in 0..warm {
                    draw(&mut r, i)?;
                }
                finish(&mut r);
                let (start, busy) = (Instant::now(), gpu_busy_ms());
                for i in warm..warm + frames / ROUNDS {
                    draw(&mut r, i)?;
                }
                finish(&mut r);
                let used = gpu_busy_ms().zip(busy).map(|(after, before)| after - before);
                *ms = ms.min(used.unwrap_or(start.elapsed().as_secs_f64() * 1000.0) / (frames / ROUNDS).max(1) as f64);
            }
        }
        let (mut worst, mut sum) = (99.0f64, 0.0);
        let mut off = 0usize;
        for i in 0..40 {
            shading.render(&mut r, looked, &program, &programs, &uniforms(i), &mut cheap)?;
            full(&mut r, &mut exact, i)?;
            if i < 20 {
                continue;
            }
            let a = read_pixels(&mut r, &mut cheap, w, h)?;
            let b = read_pixels(&mut r, &mut exact, w, h)?;
            let d = psnr(&a, &b);
            worst = worst.min(d);
            sum += d;
            off = off.max(a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| x.iter().zip(*y).any(|(p, q)| p.abs_diff(*q) > 8)).count());
            if let (39, Some(out)) = (i, out) {
                std::fs::create_dir_all(out)?;
                for (name, px) in [("cheap", a), ("full", b)] {
                    let img = image::RgbaImage::from_raw(w as u32, h as u32, px).ok_or("bad buffer")?;
                    img.save(out.join(format!("{}-{name}.png", kind.key())))?;
                }
            }
        }
        println!(
            "{:<10} full {:5.2} ms | stencil {:5.2} | spots {:5.2} | lines {:5.2} | plain {:5.2} | {looked:?}: psnr mean {:4.1} worst {:4.1} dB | visibly off {:.3} % of pixels",
            kind.key(), ms[0], ms[1], ms[2], ms[3], ms[4], sum / 20.0, worst, off as f64 * 100.0 / f64::from(w * h)
        );
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (w, h) = std::env::var("WP_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
        })
        .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));

    if args.first().map(String::as_str) == Some("--adaptive") {
        let node = args.get(1).cloned().unwrap_or_else(|| "/dev/dri/renderD128".into());
        let frames = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120);
        return bench_adaptive(&node, w, h, frames, args.get(3).map(Path::new));
    }

    if args.first().map(String::as_str) == Some("--bench") {
        let node = args
            .get(1)
            .cloned()
            .unwrap_or_else(|| "/dev/dri/renderD128".into());
        let frames = args
            .get(2)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(30)
            .max(1);
        bench_shaders(&node, w, h, frames)?;
        return Ok(());
    }

    if args.first().map(String::as_str) == Some("--accent") {
        let out = args
            .get(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_out_dir().join("accent"));
        let node = args
            .get(2)
            .cloned()
            .unwrap_or_else(|| "/dev/dri/renderD128".into());
        render_accent_previews(&out, &node, ACCENT_PREVIEW_WIDTH, ACCENT_PREVIEW_HEIGHT)?;
        return Ok(());
    }

    let out = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(default_out_dir);
    let node = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "/dev/dri/renderD128".into());

    render_previews(&out, &node, w, h)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generates all 50 1920x1200 previews into `docs/wallpapers/` on the local GPU.
    #[test]
    #[ignore]
    fn generate_docs_wallpapers_previews() {
        let out = default_out_dir();
        let count = render_previews(&out, "/dev/dri/renderD128", DEFAULT_WIDTH, DEFAULT_HEIGHT)
            .expect("render wallpaper previews on GPU");
        assert_eq!(count, Kind::ALL.len() * LOCK_STAGES.len());
    }

    /// Generates all 60 1280x800 accent previews into `docs/wallpapers/accent/` on the local GPU.
    #[test]
    #[ignore]
    fn generate_docs_wallpapers_accent_previews() {
        let out = default_out_dir().join("accent");
        let count = render_accent_previews(
            &out,
            "/dev/dri/renderD128",
            ACCENT_PREVIEW_WIDTH,
            ACCENT_PREVIEW_HEIGHT,
        )
        .expect("render accent wallpaper previews on GPU");
        assert_eq!(count, Kind::ALL.len() * ACCENTS.len());
    }

    /// Benchmarks GPU frame time at 1920x1200 for all 10 wallpaper shaders.
    #[test]
    #[ignore]
    fn benchmark_wallpaper_shaders() {
        let res = bench_shaders("/dev/dri/renderD128", DEFAULT_WIDTH, DEFAULT_HEIGHT, 30)
            .expect("benchmark wallpaper shaders on GPU");
        assert_eq!(res.len(), Kind::ALL.len());
    }

    /// Verifies that `u_accent` compiles and changes rendered pixels on the GPU for every shader.
    #[test]
    #[ignore]
    fn gpu_accent_uniform_affects_all_ten_shaders() {
        let (_gbm, mut renderer) = create_renderer("/dev/dri/renderD128").expect("open GPU");
        let names = uniform_names();
        let (w, h) = (160, 100);
        let mut tex: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, Size::from((w, h)))
            .expect("create offscreen buffer");

        for kind in Kind::ALL {
            let program = renderer
                .compile_custom_pixel_shader(kind.shader(), &names)
                .expect("compile shader with u_accent");
            let mut render_rgb = |rgb: u32| -> Vec<u8> {
                let p = Params {
                    time: PREVIEW_TIME_SECS,
                    lock: 0.0,
                    dark: true,
                    accent: accent_from_rgb(rgb),
                    ..Params::default()
                };
                let uniforms = build_uniforms(&p);
                let mapping = {
                    let mut fb = renderer.bind(&mut tex).expect("bind");
                    {
                        let mut frame = renderer
                            .render(&mut fb, Size::from((w, h)), Transform::Normal)
                            .expect("render");
                        frame
                            .render_pixel_shader_to(
                                &program,
                                Rectangle::from_size(Size::from((w as f64, h as f64))),
                                Rectangle::from_size(Size::from((w, h))),
                                Size::from((w, h)),
                                None,
                                1.0,
                                &uniforms,
                            )
                            .expect("draw shader");
                        let sync = frame.finish().expect("finish");
                        let _ = sync.wait();
                    }
                    renderer
                        .copy_framebuffer(
                            &fb,
                            Rectangle::from_size(Size::from((w, h))),
                            Fourcc::Abgr8888,
                        )
                        .expect("copy")
                };
                renderer.map_texture(&mapping).expect("map").to_vec()
            };

            let ocean = render_rgb(0x38BDF8);
            let coral = render_rgb(0xFB7185);
            let diff_px = ocean
                .as_chunks::<4>()
                .0
                .iter()
                .zip(coral.as_chunks::<4>().0.iter())
                .filter(|(a, b)| a[0].abs_diff(b[0]) > 4 || a[1].abs_diff(b[1]) > 4 || a[2].abs_diff(b[2]) > 4)
                .count();
            assert!(
                diff_px > (w * h) as usize / 4,
                "{}: u_accent did not visibly change enough pixels ({diff_px})",
                kind.key()
            );
        }
    }
}
