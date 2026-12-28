//! FavorOS Image Viewer: `favor-viewer <image|folder>`. Arrows browse the folder, wheel zooms,
//! double click toggles 100 % / fit, R rotates, Delete moves to the recycle bin.
//! `favor-viewer --screenshots <dir>` renders a demo off-screen.

use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

slint::include_modules!();

const EXTS: [&str; 15] =
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "svg", "svgz", "avif", "heic", "heif", "jxl"];

/// Formats the built-in decoders do not read: the system's gdk-pixbuf loaders do (librsvg,
/// libheif, libjxl), opened at run time.
mod pixbuf {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::path::Path;

    type NewAtScale = unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, *mut *mut c_void) -> *mut c_void;
    type GetInt = unsafe extern "C" fn(*const c_void) -> c_int;
    type GetPixels = unsafe extern "C" fn(*const c_void) -> *const u8;
    type Unref = unsafe extern "C" fn(*mut c_void);

    unsafe fn sym<T>(lib: *mut c_void, name: &str) -> Option<T> {
        let n = CString::new(name).ok()?;
        let p = libc::dlsym(lib, n.as_ptr());
        (!p.is_null()).then(|| std::mem::transmute_copy(&p))
    }

    /// RGBA pixels and size. Vector images render up to `max` on their longer side.
    pub fn load(path: &Path, vector: bool, max: i32) -> Result<(Vec<u8>, u32, u32), String> {
        // SAFETY: dlopen/dlsym of the system library and calls with the documented signatures;
        // the pixbuf is read within its row bounds and released once.
        unsafe {
            let name = CString::new("libgdk_pixbuf-2.0.so.0").unwrap();
            let lib = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return Err("gdk-pixbuf".into());
            }
            let (Some(new), Some(width), Some(height), Some(stride), Some(chans), Some(alpha), Some(pixels), Some(unref)) = (
                sym::<NewAtScale>(lib, "gdk_pixbuf_new_from_file_at_scale"),
                sym::<GetInt>(lib, "gdk_pixbuf_get_width"),
                sym::<GetInt>(lib, "gdk_pixbuf_get_height"),
                sym::<GetInt>(lib, "gdk_pixbuf_get_rowstride"),
                sym::<GetInt>(lib, "gdk_pixbuf_get_n_channels"),
                sym::<GetInt>(lib, "gdk_pixbuf_get_has_alpha"),
                sym::<GetPixels>(lib, "gdk_pixbuf_read_pixels"),
                sym::<Unref>(lib, "g_object_unref"),
            ) else {
                return Err("gdk-pixbuf".into());
            };
            let c = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
            let mut err: *mut c_void = std::ptr::null_mut();
            let (w, h) = if vector { (max, max) } else { (-1, -1) };
            let pb = new(c.as_ptr(), w, h, 1, &mut err);
            if pb.is_null() {
                // GError { domain: u32, code: i32, message: *char }
                let msg = if err.is_null() {
                    "unsupported".to_string()
                } else {
                    let m = *(err as *const u8).add(8).cast::<*const c_char>();
                    if m.is_null() { "unsupported".into() } else { std::ffi::CStr::from_ptr(m).to_string_lossy().into_owned() }
                };
                return Err(msg);
            }
            let (w, h, rs, n, a) = (width(pb), height(pb), stride(pb), chans(pb), alpha(pb) != 0);
            let px = pixels(pb);
            let ok = w > 0 && h > 0 && !px.is_null() && (n == 4 && a || n == 3 && !a);
            let mut out = Vec::with_capacity(if ok { (w * h * 4) as usize } else { 0 });
            if ok {
                for y in 0..h as usize {
                    let row = std::slice::from_raw_parts(px.add(y * rs as usize), w as usize * n as usize);
                    if n == 4 {
                        out.extend_from_slice(row);
                    } else {
                        for p in row.chunks_exact(3) {
                            out.extend_from_slice(&[p[0], p[1], p[2], 255]);
                        }
                    }
                }
            }
            unref(pb);
            if ok { Ok((out, w as u32, h as u32)) } else { Err("unsupported pixel format".into()) }
        }
    }
}

fn decode(path: &Path) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let builtin = !matches!(ext.as_str(), "svg" | "svgz" | "avif" | "heic" | "heif" | "jxl");
    if builtin {
        if let Ok(img) = image::open(path) {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            return Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h));
        }
    }
    let (px, w, h) = pixbuf::load(path, matches!(ext.as_str(), "svg" | "svgz"), 2048)?;
    Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px, w, h))
}

pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Images of a folder in natural order (file2 < file10).
pub fn siblings(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && is_image(p)).collect();
    v.sort_by_key(|p| natural_key(&p.file_name().unwrap_or_default().to_string_lossy()));
    v
}

/// Sort key that compares digit runs numerically.
pub fn natural_key(s: &str) -> Vec<(u8, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut digits = false;
    for c in s.to_lowercase().chars() {
        if c.is_ascii_digit() != digits && !cur.is_empty() {
            out.push(chunk(&cur, digits));
            cur.clear();
        }
        digits = c.is_ascii_digit();
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(chunk(&cur, digits));
    }
    out
}

fn chunk(s: &str, digits: bool) -> (u8, String) {
    if digits {
        let t = s.trim_start_matches('0');
        (0, format!("{:0>20}", t))
    } else {
        (1, s.to_string())
    }
}

fn human(b: u64) -> String {
    favor_config::i18n::size(b)
}

/// Moves a file into C:\$Recycle.Bin (same layout as the Files app).
fn to_trash(path: &Path) -> std::io::Result<()> {
    let root = favor_config::favor_root();
    let bin = root.join("drive_c").join("$Recycle.Bin");
    std::fs::create_dir_all(&bin)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let stored = bin.join(format!("{stamp}__{name}"));
    if std::fs::rename(path, &stored).is_err() {
        std::fs::copy(path, &stored)?;
        std::fs::remove_file(path)?;
    }
    let orig = std::fs::canonicalize(path.parent().unwrap_or(Path::new("/"))).unwrap_or_default().join(&name);
    std::fs::write(bin.join(format!("{stamp}__{name}.favor_meta")), orig.to_string_lossy().as_bytes())
}

thread_local! {
    /// Generation of the picture the UI waits for.
    static CURRENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Default)]
struct State {
    files: Vec<PathBuf>,
    index: usize,
    generation: u64,
}

fn show(ui: &ViewerWindow, st: &Rc<RefCell<State>>) {
    let (path, pos, total, gen) = {
        let mut s = st.borrow_mut();
        s.generation += 1;
        match s.files.get(s.index) {
            Some(p) => (p.clone(), s.index, s.files.len(), s.generation),
            None => {
                ui.set_file_name("".into());
                ui.set_picture(Image::default());
                ui.set_error(ui.get_t_no_images());
                ui.set_has_prev(false);
                ui.set_has_next(false);
                return;
            }
        }
    };
    ui.set_file_name(path.file_name().unwrap_or_default().to_string_lossy().as_ref().into());
    ui.set_position(if total > 1 { format!("{} / {}", pos + 1, total).into() } else { "".into() });
    ui.set_has_prev(pos > 0);
    ui.set_has_next(pos + 1 < total);
    ui.set_zoom(0.0);
    ui.set_rotation(0);
    ui.set_error("".into());
    let weak = ui.as_weak();
    CURRENT.with(|c| c.set(gen));
    // Decode off the UI thread; drop the result if the user moved on meanwhile.
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    std::thread::spawn(move || {
        let r: Result<SharedPixelBuffer<Rgba8Pixel>, String> = decode(&path);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            if CURRENT.with(|c| c.get()) != gen {
                return;
            }
            match r {
                Ok(buf) => {
                    ui.set_info(format!("{} × {} · {}", buf.width(), buf.height(), human(size)).into());
                    ui.set_picture(Image::from_rgba8(buf));
                }
                Err(e) => {
                    ui.set_picture(Image::default());
                    ui.set_info("".into());
                    ui.set_error(format!("{}: {e}", ui.get_t_cannot_open()).into());
                }
            }
        });
    });
}

fn setup(ui: &ViewerWindow, target: Option<PathBuf>) -> Rc<RefCell<State>> {
    let st = Rc::new(RefCell::new(State::default()));
    if let Some(t) = target {
        let (dir, file) = if t.is_dir() { (t.clone(), None) } else { (t.parent().map(Path::to_path_buf).unwrap_or_default(), Some(t.clone())) };
        let mut files = siblings(&dir);
        if let Some(f) = &file {
            if !files.contains(f) {
                files.insert(0, f.clone());
            }
        }
        let index = file.and_then(|f| files.iter().position(|p| *p == f)).unwrap_or(0);
        *st.borrow_mut() = State { files, index, generation: 0 };
    }
    for forward in [false, true] {
        let (weak, st2) = (ui.as_weak(), st.clone());
        let f = move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut s = st2.borrow_mut();
                if forward && s.index + 1 < s.files.len() {
                    s.index += 1;
                } else if !forward && s.index > 0 {
                    s.index -= 1;
                } else {
                    return;
                }
            }
            show(&ui, &st2);
        };
        if forward {
            ui.on_next(f);
        } else {
            ui.on_prev(f);
        }
    }
    {
        let (weak, st2) = (ui.as_weak(), st.clone());
        ui.on_delete(move || {
            let Some(ui) = weak.upgrade() else { return };
            let path = {
                let s = st2.borrow();
                s.files.get(s.index).cloned()
            };
            let Some(path) = path else { return };
            if let Err(e) = to_trash(&path) {
                ui.set_error(e.to_string().into());
                return;
            }
            {
                let mut s = st2.borrow_mut();
                let i = s.index;
                s.files.remove(i);
                if s.index >= s.files.len() && s.index > 0 {
                    s.index -= 1;
                }
            }
            show(&ui, &st2);
        });
    }
    {
        let st2 = st.clone();
        ui.on_open_folder(move || {
            let s = st2.borrow();
            if let Some(dir) = s.files.get(s.index).and_then(|p| p.parent()) {
                let _ = std::process::Command::new("favor-files").arg(dir).spawn();
            }
        });
    }
    show(ui, &st);
    st
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--screenshots") {
        return shots(Path::new(args.get(i + 1).map(String::as_str).unwrap_or(".")));
    }
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let ui = ViewerWindow::new()?;
    favor_ui::init_app("favor-viewer", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    let _st = setup(&ui, args.get(1).map(PathBuf::from));
    ui.run()?;
    Ok(())
}

fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    favor_ui::apply_language("ru");
    let ui = ViewerWindow::new()?;
    ui.global::<Theme>().set_animations(false);
    let demo = std::env::temp_dir().join("favor-viewer-demo");
    std::fs::create_dir_all(&demo)?;
    let mut img = image::RgbImage::new(1600, 1000);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let t = x as f32 / 1600.0;
        let u = y as f32 / 1000.0;
        *px = image::Rgb([(30.0 + 200.0 * t) as u8, (40.0 + 120.0 * u) as u8, (160.0 + 80.0 * (1.0 - t)) as u8]);
    }
    img.save(demo.join("закат 2.png"))?;
    img.save(demo.join("закат 10.png"))?;
    let _st = setup(&ui, Some(demo.join("закат 2.png")));
    let (w, h) = favor_ui::shot_size(1100, 700);
    window.set_size(slint::PhysicalSize::new(w, h));
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        ui.global::<Theme>().set_touch(true);
        ui.global::<Theme>().set_finger(1.0);
    }
    ui.show()?;
    // Let the decoder thread finish and deliver.
    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        // invoke_from_event_loop callbacks run when the platform processes events; the
        // minimal platform has no loop, so pull the picture synchronously as a fallback.
    }
    if ui.get_picture().size().width == 0 {
        let rgba = image::open(demo.join("закат 2.png"))?.to_rgba8();
        let (iw, ih) = rgba.dimensions();
        ui.set_picture(Image::from_rgba8(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), iw, ih)));
        ui.set_info(format!("{iw} × {ih} · 4.6 MB").into());
    }
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let mut out = image::RgbaImage::new(w, h);
    for (px, c) in out.pixels_mut().zip(buf.iter()) {
        *px = image::Rgba([c.red, c.green, c.blue, 255]);
    }
    out.save(dir.join("viewer.png"))?;
    let _ = std::fs::remove_dir_all(&demo);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sorting_and_filters() {
        let mut v = vec!["img10.png", "img2.png", "Img1.png"];
        v.sort_by_key(|s| natural_key(s));
        assert_eq!(v, vec!["Img1.png", "img2.png", "img10.png"]);
        assert!(is_image(Path::new("a.JPG")) && !is_image(Path::new("a.txt")));
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn svg_renders_through_the_system_loaders() {
        let d = std::env::temp_dir().join(format!("favor-viewer-svg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.svg");
        std::fs::write(&p, r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#ff0000"/></svg>"##).unwrap();
        match decode(&p) {
            Ok(buf) => {
                assert_eq!((buf.width(), buf.height()), (1024, 2048));
                let px = buf.as_slice()[buf.as_slice().len() / 2];
                assert_eq!((px.r, px.g, px.b, px.a), (255, 0, 0, 255));
            }
            // A build machine without gdk-pixbuf: nothing to check here.
            Err(e) if e == "gdk-pixbuf" => {}
            Err(e) => panic!("{e}"),
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
