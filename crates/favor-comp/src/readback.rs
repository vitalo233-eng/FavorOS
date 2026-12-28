//! Pictures of the screen for somebody far away, without making the screen wait for them.
//!
//! Reading pixels back the plain way stops everything until the graphics chip has drawn them and the
//! processor has copied them; on a phone that is 60–300 ms for one picture, and the finger waits as
//! long. Here the chip writes into memory both can see, and another thread takes the pixels from there
//! once the chip says that it is done.

use std::{
    ffi::c_void,
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
        Arc,
    },
};

use smithay::{
    backend::{
        allocator::Fourcc,
        egl::{fence::EGLFence, get_proc_address},
        renderer::{
            damage::OutputDamageTracker,
            element::RenderElement,
            gles::{ffi, GlesRenderer, GlesTexture},
            Bind, Color32F, Offscreen, Renderer, Texture,
        },
    },
    output::Output,
    utils::{Physical, Scale, Size, Transform},
};

/// While one picture is taken over by the thread the next may already be drawn.
const SLOTS: usize = 2;
/// `GL_MAP_READ_BIT | GL_MAP_PERSISTENT_BIT_EXT | GL_MAP_COHERENT_BIT_EXT`
const SHARED: u32 = 0x0001 | 0x0040 | 0x0080;

type BufferStorage = unsafe extern "C" fn(u32, isize, *const c_void, u32);

struct Slot {
    pbo: u32,
    at: *const u8,
    len: usize,
    busy: Arc<AtomicBool>,
}

/// Pixels in memory shared with the chip. Its slot is not touched until `busy` is off.
struct Ready {
    at: *const u8,
    size: (u32, u32),
    drawn: OwnedFd,
    busy: Arc<AtomicBool>,
    to: Box<dyn FnOnce(u32, u32, Vec<u32>) + Send>,
}

// SAFETY: the memory stays mapped as long as the program runs, and only the thread reads it while
// the slot is busy.
unsafe impl Send for Ready {}

#[derive(Default)]
pub struct Readback {
    /// It did not work here once: the plain way from then on.
    refused: bool,
    storage: Option<BufferStorage>,
    slots: Vec<Slot>,
    target: Option<(Size<i32, Physical>, GlesTexture)>,
    thread: Option<Sender<Ready>>,
}

impl std::fmt::Debug for Readback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Readback").field("refused", &self.refused).field("slots", &self.slots.len()).finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// The picture is on its way.
    Yes,
    /// The pictures before are not done yet.
    Later,
    /// Not on this computer: take it the plain way.
    No,
}

impl Readback {
    pub fn take<R, E>(
        &mut self,
        renderer: &mut R,
        gles: fn(&mut R) -> &mut GlesRenderer,
        output: &Output,
        elements: &[E],
        clear: Color32F,
        to: impl FnOnce(u32, u32, Vec<u32>) + Send + 'static,
    ) -> Taken
    where
        R: Renderer + Offscreen<GlesTexture> + Bind<GlesTexture>,
        R::TextureId: Texture,
        E: RenderElement<R>,
    {
        if self.refused {
            return Taken::No;
        }
        if self.slots.len() == SLOTS && self.slots.iter().all(|s| s.busy.load(Ordering::Acquire)) {
            return Taken::Later;
        }
        match self.draw(renderer, gles, output, elements, clear, Box::new(to)) {
            Ok(()) => Taken::Yes,
            Err(e) => {
                tracing::info!("Pictures of the screen are read the plain way: {e}");
                self.refused = true;
                Taken::No
            }
        }
    }

    fn draw<R, E>(
        &mut self,
        renderer: &mut R,
        gles: fn(&mut R) -> &mut GlesRenderer,
        output: &Output,
        elements: &[E],
        clear: Color32F,
        to: Box<dyn FnOnce(u32, u32, Vec<u32>) + Send>,
    ) -> Result<(), String>
    where
        R: Renderer + Offscreen<GlesTexture> + Bind<GlesTexture>,
        R::TextureId: Texture,
        E: RenderElement<R>,
    {
        let mode = output.current_mode().ok_or("no mode")?;
        let size = output.current_transform().transform_size(mode.size);
        if size.w <= 0 || size.h <= 0 {
            return Err("no size".into());
        }
        if self.storage.is_none() {
            self.storage = Some(storage(gles(renderer))?);
        }
        if self.target.as_ref().is_none_or(|(s, _)| *s != size) {
            self.target = None;
            let texture = Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, (size.w, size.h).into()).map_err(|e| e.to_string())?;
            self.target = Some((size, texture));
        }
        let (_, texture) = self.target.as_mut().ok_or("no target")?;
        {
            let mut fb = renderer.bind(texture).map_err(|e| e.to_string())?;
            let scale = Scale::from(output.current_scale().fractional_scale());
            OutputDamageTracker::new(size, scale, Transform::Normal)
                .render_output(renderer, &mut fb, 0, elements, clear)
                .map_err(|e| e.to_string())?;
        }
        let texture = texture.tex_id();
        self.read(gles(renderer), texture, size, to)
    }

    fn read(
        &mut self,
        gles: &mut GlesRenderer,
        texture: u32,
        size: Size<i32, Physical>,
        to: Box<dyn FnOnce(u32, u32, Vec<u32>) + Send>,
    ) -> Result<(), String> {
        let len = size.w as usize * size.h as usize * 4;
        let storage = self.storage.ok_or("no shared memory")?;
        let display = gles.egl_context().display().clone();
        let slots = &mut self.slots;
        let (at, busy, drawn) = gles
            .with_context(|gl| -> Result<_, String> {
                // SAFETY: plain GL with the context current; what it changes is set back.
                unsafe {
                    while gl.GetError() != ffi::NO_ERROR {}
                    // Another size: a slot nobody reads any more is made anew.
                    slots.retain(|s| {
                        let keep = s.len == len || s.busy.load(Ordering::Acquire);
                        if !keep {
                            gl.DeleteBuffers(1, &s.pbo);
                        }
                        keep
                    });
                    let free = slots.iter().position(|s| s.len == len && !s.busy.load(Ordering::Acquire));
                    let i = match free {
                        Some(i) => i,
                        None => {
                            slots.push(new_slot(gl, storage, len)?);
                            slots.len() - 1
                        }
                    };
                    let slot = &slots[i];
                    let (mut fbo, mut before) = (0, 0);
                    gl.GetIntegerv(ffi::READ_FRAMEBUFFER_BINDING, &mut before);
                    gl.GenFramebuffers(1, &mut fbo);
                    gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, fbo);
                    gl.FramebufferTexture2D(ffi::READ_FRAMEBUFFER, ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D, texture, 0);
                    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, slot.pbo);
                    gl.ReadBuffer(ffi::COLOR_ATTACHMENT0);
                    gl.ReadPixels(0, 0, size.w, size.h, ffi::RGBA, ffi::UNSIGNED_BYTE, std::ptr::null_mut());
                    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
                    gl.BindFramebuffer(ffi::READ_FRAMEBUFFER, before as u32);
                    gl.DeleteFramebuffers(1, &fbo);
                    let err = gl.GetError();
                    if err != ffi::NO_ERROR {
                        return Err(format!("error {err:#x} of the read"));
                    }
                    let fence = EGLFence::create(&display).map_err(|e| e.to_string())?;
                    gl.Flush();
                    let drawn = fence.export().map_err(|e| e.to_string())?;
                    slot.busy.store(true, Ordering::Release);
                    Ok((slot.at, slot.busy.clone(), drawn))
                }
            })
            .map_err(|e| e.to_string())??;
        let ready = Ready { at, size: (size.w as u32, size.h as u32), drawn, busy, to };
        let thread = match &self.thread {
            Some(t) => t,
            None => {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::Builder::new().name("favor-readback".into()).spawn(move || takes(rx)).map_err(|e| e.to_string())?;
                self.thread.insert(tx)
            }
        };
        thread.send(ready).map_err(|_| "the thread is gone".to_string())
    }
}

fn storage(gles: &mut GlesRenderer) -> Result<BufferStorage, String> {
    let known = gles
        .with_context(|gl| unsafe {
            let s = gl.GetString(ffi::EXTENSIONS);
            !s.is_null() && std::ffi::CStr::from_ptr(s.cast()).to_string_lossy().split(' ').any(|e| e == "GL_EXT_buffer_storage")
        })
        .map_err(|e| e.to_string())?;
    if !known {
        return Err("no GL_EXT_buffer_storage".into());
    }
    // SAFETY: the extension is there, so the function is; its signature is the one of the extension.
    unsafe {
        let f = get_proc_address("glBufferStorageEXT");
        if f.is_null() {
            return Err("no glBufferStorageEXT".into());
        }
        Ok(std::mem::transmute::<*const c_void, BufferStorage>(f))
    }
}

/// # Safety
/// The context of `gl` is current.
unsafe fn new_slot(gl: &ffi::Gles2, storage: BufferStorage, len: usize) -> Result<Slot, String> {
    let mut pbo = 0;
    gl.GenBuffers(1, &mut pbo);
    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, pbo);
    storage(ffi::PIXEL_PACK_BUFFER, len as isize, std::ptr::null(), SHARED);
    let at = gl.MapBufferRange(ffi::PIXEL_PACK_BUFFER, 0, len as isize, SHARED).cast::<u8>().cast_const();
    gl.BindBuffer(ffi::PIXEL_PACK_BUFFER, 0);
    if at.is_null() {
        gl.DeleteBuffers(1, &pbo);
        return Err(format!("error {:#x} of shared memory", gl.GetError()));
    }
    Ok(Slot { pbo, at, len, busy: Arc::new(AtomicBool::new(false)) })
}

fn takes(from: Receiver<Ready>) {
    while let Ok(r) = from.recv() {
        let mut p = libc::pollfd { fd: r.drawn.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one descriptor that `r` owns. A chip that hangs does not hold the thread for ever.
        let done = unsafe { libc::poll(&mut p, 1, 1000) } > 0;
        let (w, h) = r.size;
        let pixels = done.then(|| {
            // SAFETY: the chip is done with it, and nothing is drawn there until `busy` is off.
            let rgba = unsafe { std::slice::from_raw_parts(r.at, w as usize * h as usize * 4) };
            favor_remote::rgba_to_xrgb_u32(rgba)
        });
        r.busy.store(false, Ordering::Release);
        if let Some(px) = pixels {
            (r.to)(w, h, px);
        }
    }
}
