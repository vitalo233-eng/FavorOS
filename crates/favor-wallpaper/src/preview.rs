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
use favor_wallpaper::{accent_from_rgb, Kind, Params, ACCENT_UNIFORM, UNIFORMS};

const DEFAULT_WIDTH: i32 = 1920;
const DEFAULT_HEIGHT: i32 = 1200;
const ACCENT_PREVIEW_WIDTH: i32 = 1280;
const ACCENT_PREVIEW_HEIGHT: i32 = 800;
const PREVIEW_TIME_SECS: f32 = 37.0;

const ACCENTS: [(&str, u32); 6] = [
    ("ocean", 0x38BDF8),
    ("violet", 0xA78BFA),
    ("emerald", 0x34D399),
    ("coral", 0xFB7185),
    ("amber", 0xFBBF24),
    ("graphite", 0x94A3B8),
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
        let program = renderer
            .compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;

        // Lock stages, then the overview and app-menu looks (dark and light).
        let views = [("overview", 1.0, 0.0, true), ("menu", 0.0, 1.0, true), ("overview-light", 1.0, 0.0, false), ("menu-light", 0.0, 1.0, false)];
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (w, h) = std::env::var("WP_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
        })
        .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));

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
