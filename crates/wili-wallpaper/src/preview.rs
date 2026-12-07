//! Compiles every wallpaper shader on the local GPU (surfaceless EGL on a render node) and
//! writes 1920x1200 PNG previews for desktop and lock-screen transition stages:
//! `<kind>-desktop.png`, `<kind>-lock-25.png`, `<kind>-lock-50.png`, `<kind>-lock-75.png`,
//! `<kind>-locked.png`.
//!
//! Usage: `wili-wallpaper-preview [out-dir] [/dev/dri/renderD128]`
//! Default `out-dir` is `<repo>/docs/wallpapers`.

use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::Fourcc;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer};
use smithay::utils::{DeviceFd, Rectangle, Size, Transform};
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use wili_wallpaper::{Kind, Params, UNIFORMS};

const DEFAULT_WIDTH: i32 = 1920;
const DEFAULT_HEIGHT: i32 = 1200;
const PREVIEW_TIME_SECS: f32 = 37.0;

const LOCK_STAGES: [(&str, f32); 5] = [
    ("desktop", 0.0),
    ("lock-25", 0.25),
    ("lock-50", 0.50),
    ("lock-75", 0.75),
    ("locked", 1.0),
];

fn default_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("docs")
        .join("wallpapers")
}

fn render_previews(out: &Path, node: &str, w: i32, h: i32) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;

    let file = OpenOptions::new().read(true).write(true).open(node)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd)?;
    // SAFETY: the GBM device lives until the end of this function, longer than the display.
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    // SAFETY: the context was just created for this thread and is used only here.
    let mut renderer = unsafe { GlesRenderer::new(context)? };

    let names: Vec<UniformName> = UNIFORMS
        .iter()
        .map(|n| UniformName::new(*n, UniformType::_1f))
        .collect();
    let mut written = 0usize;

    for kind in Kind::ALL {
        let program = renderer
            .compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;

        for (suffix, lock) in LOCK_STAGES {
            let p = Params {
                time: PREVIEW_TIME_SECS,
                lock,
                dark: true,
                ..Params::default()
            };
            let values = p.uniform_values();
            let uniforms: Vec<Uniform> = UNIFORMS
                .iter()
                .zip(values)
                .map(|(n, v)| Uniform::new(*n, v))
                .collect();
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(default_out_dir);
    let node = args
        .next()
        .unwrap_or_else(|| "/dev/dri/renderD128".into());

    let (w, h) = std::env::var("WP_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
        })
        .unwrap_or((DEFAULT_WIDTH, DEFAULT_HEIGHT));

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
}
