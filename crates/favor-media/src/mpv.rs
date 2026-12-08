//! Minimal libmpv binding, loaded with dlopen at run time (no build-time dependency): playback,
//! properties, events and the software render API (frames as RGB0 pixels).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;

#[repr(C)]
struct RenderParam {
    ty: c_int,
    data: *mut c_void,
}

#[repr(C)]
pub struct RawEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
struct EventEndFile {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
    playlist_insert_id: i64,
    playlist_insert_num_entries: c_int,
}

const PARAM_INVALID: c_int = 0;
const PARAM_API_TYPE: c_int = 1;
const PARAM_SW_SIZE: c_int = 17;
const PARAM_SW_FORMAT: c_int = 18;
const PARAM_SW_STRIDE: c_int = 19;
const PARAM_SW_POINTER: c_int = 20;
const UPDATE_FRAME: u64 = 1;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_VIDEO_RECONFIG: c_int = 17;
/// `mpv_end_file_reason`: 0 EOF, 2 stopped, 3 quit, 4 error, 5 redirect.
pub const END_ERROR: c_int = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    FileLoaded,
    VideoReconfig,
    EndFile { reason: i32, error: i32 },
    Shutdown,
}

type UpdateCb = unsafe extern "C" fn(*mut c_void);

struct Api {
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    get_property_string: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    command: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    wait_event: unsafe extern "C" fn(*mut c_void, f64) -> *mut RawEvent,
    free: unsafe extern "C" fn(*mut c_void),
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
    render_create: unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> c_int,
    render_set_update_callback: unsafe extern "C" fn(*mut c_void, Option<UpdateCb>, *mut c_void),
    render_update: unsafe extern "C" fn(*mut c_void) -> u64,
    render_render: unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> c_int,
    render_free: unsafe extern "C" fn(*mut c_void),
}

fn load_api() -> Result<Api, String> {
    // SAFETY: dlopen/dlsym with NUL-terminated names; symbols are cast to their documented C
    // signatures from mpv/client.h and mpv/render.h.
    unsafe {
        let mut lib = ptr::null_mut();
        for name in [c"libmpv.so.2", c"libmpv.so.1", c"libmpv.so"] {
            lib = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if !lib.is_null() {
                break;
            }
        }
        if lib.is_null() {
            return Err("libmpv is not installed".into());
        }
        macro_rules! sym {
            ($n:literal) => {{
                let p = libc::dlsym(lib, concat!($n, "\0").as_ptr() as *const c_char);
                if p.is_null() {
                    return Err(format!("libmpv: missing {}", $n));
                }
                std::mem::transmute::<*mut c_void, _>(p)
            }};
        }
        Ok(Api {
            create: sym!("mpv_create"),
            initialize: sym!("mpv_initialize"),
            set_option_string: sym!("mpv_set_option_string"),
            set_property_string: sym!("mpv_set_property_string"),
            get_property_string: sym!("mpv_get_property_string"),
            command: sym!("mpv_command"),
            wait_event: sym!("mpv_wait_event"),
            free: sym!("mpv_free"),
            terminate_destroy: sym!("mpv_terminate_destroy"),
            error_string: sym!("mpv_error_string"),
            render_create: sym!("mpv_render_context_create"),
            render_set_update_callback: sym!("mpv_render_context_set_update_callback"),
            render_update: sym!("mpv_render_context_update"),
            render_render: sym!("mpv_render_context_render"),
            render_free: sym!("mpv_render_context_free"),
        })
    }
}

pub struct Mpv {
    api: Api,
    ctx: *mut c_void,
    render: *mut c_void,
    /// Boxed so the pointer handed to mpv stays valid.
    _wake: Box<Box<dyn Fn() + Send + Sync>>,
}

unsafe extern "C" fn on_update(data: *mut c_void) {
    // SAFETY: `data` is the `Box<dyn Fn>` owned by `Mpv` for the render context's lifetime.
    let f = unsafe { &*(data as *const Box<dyn Fn() + Send + Sync>) };
    f();
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

impl Mpv {
    /// Creates a player; `wake` runs on mpv's thread whenever a new frame is ready.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Result<Self, String> {
        let api = load_api()?;
        // SAFETY: libmpv calls in the documented order: create → options → initialize →
        // render context.
        unsafe {
            let ctx = (api.create)();
            if ctx.is_null() {
                return Err("mpv_create failed".into());
            }
            for (k, v) in [
                ("vo", "libmpv"),
                ("hwdec", "no"),
                ("keep-open", "yes"),
                ("idle", "yes"),
                ("input-default-bindings", "no"),
                ("input-vo-keyboard", "no"),
                ("osc", "no"),
                ("ytdl", "no"),
                ("terminal", "no"),
                ("audio-client-name", "FavorOS Media"),
                ("volume-max", "150"),
                ("sub-auto", "fuzzy"),
                ("audio-display", "embedded-first"),
            ] {
                (api.set_option_string)(ctx, cstr(k).as_ptr(), cstr(v).as_ptr());
            }
            let rc = (api.initialize)(ctx);
            if rc < 0 {
                (api.terminate_destroy)(ctx);
                return Err(format!("mpv_initialize: {rc}"));
            }
            let sw = cstr("sw");
            let mut params = [
                RenderParam { ty: PARAM_API_TYPE, data: sw.as_ptr() as *mut c_void },
                RenderParam { ty: PARAM_INVALID, data: ptr::null_mut() },
            ];
            let mut render = ptr::null_mut();
            let rc = (api.render_create)(&mut render, ctx, params.as_mut_ptr());
            if rc < 0 {
                (api.terminate_destroy)(ctx);
                return Err(format!("mpv render context: {rc}"));
            }
            let wake: Box<Box<dyn Fn() + Send + Sync>> = Box::new(Box::new(wake));
            (api.render_set_update_callback)(render, Some(on_update), &*wake as *const _ as *mut c_void);
            Ok(Mpv { api, ctx, render, _wake: wake })
        }
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        // SAFETY: NULL-terminated array of valid C strings that outlive the call.
        let rc = unsafe { (self.api.command)(self.ctx, ptrs.as_mut_ptr()) };
        if rc < 0 {
            Err(self.error(rc))
        } else {
            Ok(())
        }
    }

    fn error(&self, rc: c_int) -> String {
        // SAFETY: mpv_error_string returns a static string.
        unsafe { CStr::from_ptr((self.api.error_string)(rc)).to_string_lossy().into_owned() }
    }

    pub fn set(&self, name: &str, value: &str) {
        // SAFETY: valid C strings for the duration of the call.
        unsafe { (self.api.set_property_string)(self.ctx, cstr(name).as_ptr(), cstr(value).as_ptr()) };
    }

    pub fn get(&self, name: &str) -> Option<String> {
        // SAFETY: the returned string is owned by us and released with mpv_free.
        unsafe {
            let p = (self.api.get_property_string)(self.ctx, cstr(name).as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.api.free)(p as *mut c_void);
            Some(s)
        }
    }

    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name)?.parse().ok()
    }

    /// Pending events (non-blocking).
    pub fn events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            // SAFETY: mpv_wait_event returns a pointer valid until the next call.
            let ev = unsafe { &*(self.api.wait_event)(self.ctx, 0.0) };
            match ev.event_id {
                EVENT_NONE => break,
                EVENT_FILE_LOADED => out.push(Event::FileLoaded),
                EVENT_VIDEO_RECONFIG => out.push(Event::VideoReconfig),
                EVENT_SHUTDOWN => out.push(Event::Shutdown),
                EVENT_END_FILE if !ev.data.is_null() => {
                    // SAFETY: END_FILE events carry `mpv_event_end_file`.
                    let e = unsafe { &*(ev.data as *const EventEndFile) };
                    out.push(Event::EndFile { reason: e.reason, error: e.error });
                }
                _ => {}
            }
        }
        out
    }

    /// True when mpv has a new frame to draw.
    pub fn frame_ready(&self) -> bool {
        // SAFETY: render context is valid while `self` lives.
        unsafe { (self.api.render_update)(self.render) & UPDATE_FRAME != 0 }
    }

    /// Renders the current frame scaled to `w`×`h` into `buf` (RGB0, stride `w*4`).
    pub fn render(&self, w: u32, h: u32, buf: &mut [u8]) -> bool {
        if w == 0 || h == 0 || buf.len() < (w * h * 4) as usize {
            return false;
        }
        let mut size = [w as c_int, h as c_int];
        let fmt = cstr("rgb0");
        let mut stride: usize = w as usize * 4;
        let mut params = [
            RenderParam { ty: PARAM_SW_SIZE, data: size.as_mut_ptr() as *mut c_void },
            RenderParam { ty: PARAM_SW_FORMAT, data: fmt.as_ptr() as *mut c_void },
            RenderParam { ty: PARAM_SW_STRIDE, data: &mut stride as *mut usize as *mut c_void },
            RenderParam { ty: PARAM_SW_POINTER, data: buf.as_mut_ptr() as *mut c_void },
            RenderParam { ty: PARAM_INVALID, data: ptr::null_mut() },
        ];
        // SAFETY: the buffer holds w*h*4 bytes and all params outlive the call.
        unsafe { (self.api.render_render)(self.render, params.as_mut_ptr()) >= 0 }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the render context must be freed before the core is destroyed.
        unsafe {
            (self.api.render_free)(self.render);
            (self.api.terminate_destroy)(self.ctx);
        }
    }
}

/// `01:02:03` / `02:03`.
pub fn format_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn times() {
        assert_eq!(super::format_time(0.0), "0:00");
        assert_eq!(super::format_time(75.4), "1:15");
        assert_eq!(super::format_time(3725.0), "1:02:05");
    }
}
