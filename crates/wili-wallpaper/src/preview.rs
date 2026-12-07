//! Compiles every wallpaper shader on the local GPU (surfaceless EGL on a render node) and
//! writes PNG previews: `wili-wallpaper-preview <out-dir> [/dev/dri/renderD128]`.

use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::allocator::Fourcc;
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::egl::{EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Bind, ExportMem, Frame, Offscreen, Renderer};
use smithay::utils::{DeviceFd, Rectangle, Size, Transform};
use std::fs::OpenOptions;
use std::os::fd::OwnedFd;
use wili_wallpaper::{Kind, Params, UNIFORMS};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let out = std::path::PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let node = args.next().unwrap_or_else(|| "/dev/dri/renderD128".into());
    std::fs::create_dir_all(&out)?;

    let file = OpenOptions::new().read(true).write(true).open(&node)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file)));
    let gbm = GbmDevice::new(fd)?;
    // SAFETY: the GBM device lives until the end of main, longer than the display.
    let display = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&display)?;
    // SAFETY: the context was just created for this thread and is used only here.
    let mut renderer = unsafe { GlesRenderer::new(context)? };

    // WP_SIZE=3840x2160 renders full-size stills; default is a quick preview.
    let (w, h) = std::env::var("WP_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<i32>().ok()?, b.parse::<i32>().ok()?))
        })
        .unwrap_or((960, 600));
    let names: Vec<UniformName> = UNIFORMS.iter().map(|n| UniformName::new(*n, UniformType::_1f)).collect();
    for kind in Kind::ALL {
        let program = renderer.compile_custom_pixel_shader(kind.shader(), &names)
            .map_err(|e| format!("{}: shader compile failed: {e:?}", kind.key()))?;
        for (dark, lock) in [(true, 0.0f32), (false, 0.0), (true, 1.0)] {
            let p = Params { time: 37.0, lock, dark, ..Params::default() };
            let values = p.uniform_values();
            let uniforms: Vec<Uniform> = UNIFORMS.iter().zip(values).map(|(n, v)| Uniform::new(*n, v)).collect();
            let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, Size::from((w, h)))?;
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
                renderer.copy_framebuffer(&fb, Rectangle::from_size(Size::from((w, h))), Fourcc::Abgr8888)?
            };
            let data = renderer.map_texture(&mapping)?;
            let img = image::RgbaImage::from_raw(w as u32, h as u32, data.to_vec()).ok_or("bad buffer")?;
            let name = out.join(format!("{}-{}{}.png", kind.key(), if dark { "dark" } else { "light" }, if lock > 0.5 { "-lock" } else { "" }));
            img.save(&name)?;
            println!("{}", name.display());
        }
    }
    Ok(())
}
