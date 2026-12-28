//! GPU render target for one Slint layer.

use slint::platform::femtovg_renderer::{FemtoVGRenderer, OpenGLInterface};
use smithay::backend::egl::{fence::EGLFence, EGLContext, EGLDisplay};
use smithay::backend::renderer::gles::ffi;
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, CStr};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

/// FBO that `glBindFramebuffer(_, 0)` is redirected to while a layer renders.
static REDIRECT_FBO: AtomicU32 = AtomicU32::new(0);
static REAL_BIND_FB: OnceLock<usize> = OnceLock::new();

extern "system" fn bind_framebuffer_hook(target: ffi::types::GLenum, fb: ffi::types::GLuint) {
    let fb = if fb == 0 { REDIRECT_FBO.load(Ordering::Relaxed) } else { fb };
    if let Some(&ptr) = REAL_BIND_FB.get() {
        // SAFETY: `ptr` is the driver's glBindFramebuffer resolved through EGL.
        let real: extern "system" fn(ffi::types::GLenum, ffi::types::GLuint) = unsafe { std::mem::transmute(ptr) };
        real(target, fb);
    }
}

fn proc_address(name: &str) -> *const c_void {
    // SAFETY: plain EGL lookup of a GL entry point.
    unsafe { smithay::backend::egl::get_proc_address(name) }
}

/// The stencil FemtoVG draws with. It means nothing outside of one frame and the layers are drawn
/// one after another, so those of one size have one together, and the last few stay for the layers
/// to come: taking and giving back that memory at each opening cost the phone tens of milliseconds.
struct Stencil {
    id: u32,
    size: (u32, u32),
}

const SPARE_STENCILS: usize = 3;

thread_local! {
    /// The newest last.
    static STENCILS: RefCell<Vec<Rc<Stencil>>> = const { RefCell::new(Vec::new()) };
}

impl Stencil {
    /// With a context of the group current.
    fn of(gl: &ffi::Gles2, size: (u32, u32)) -> Rc<Self> {
        STENCILS.with(|all| {
            let mut all = all.borrow_mut();
            let found = match all.iter().position(|s| s.size == size) {
                Some(i) => all.remove(i),
                None => {
                    let mut id = 0u32;
                    // SAFETY: plain GL calls on the current context.
                    unsafe {
                        gl.GenRenderbuffers(1, &mut id);
                        gl.BindRenderbuffer(ffi::RENDERBUFFER, id);
                        gl.RenderbufferStorage(ffi::RENDERBUFFER, ffi::STENCIL_INDEX8, size.0 as i32, size.1 as i32);
                    }
                    Rc::new(Self { id, size })
                }
            };
            all.push(found.clone());
            found
        })
    }

    /// Gives back those no layer has, but for the newest.
    fn tidy(gl: &ffi::Gles2) {
        STENCILS.with(|all| {
            let mut all = all.borrow_mut();
            let spare = all.iter().filter(|s| Rc::strong_count(s) == 1).count();
            let mut away = spare.saturating_sub(SPARE_STENCILS);
            all.retain(|s| {
                if away == 0 || Rc::strong_count(s) > 1 {
                    return true;
                }
                away -= 1;
                // SAFETY: a context of the group is current, no layer has this one.
                unsafe { gl.DeleteRenderbuffers(1, &s.id) };
                false
            });
        });
    }
}

/// Texture + FBO (+ stencil, required by FemtoVG) in a context shared with the compositor.
pub struct GlLayer {
    ctx: EGLContext,
    display: EGLDisplay,
    /// The compositor's context (the one sampling the texture): display and context handles.
    consumer: (smithay::backend::egl::ffi::egl::types::EGLDisplay, smithay::backend::egl::ffi::egl::types::EGLContext),
    gl: ffi::Gles2,
    pub texture: Cell<u32>,
    texture_owned: Cell<bool>,
    fbo: Cell<u32>,
    stencil: RefCell<Option<Rc<Stencil>>>,
    size: Cell<(u32, u32)>,
    generation: Cell<u64>,
}

impl GlLayer {
    pub fn new(display: &EGLDisplay, share: &EGLContext, width: u32, height: u32) -> Result<Rc<Self>, String> {
        let ctx = EGLContext::new_shared(display, share).map_err(|e| format!("shared context: {e}"))?;
        // SAFETY: the context belongs to this thread; surfaceless make-current.
        unsafe { ctx.make_current().map_err(|e| format!("make_current: {e}"))? };
        let gl = ffi::Gles2::load_with(proc_address);
        REAL_BIND_FB.get_or_init(|| proc_address("glBindFramebuffer") as usize);
        let consumer = (**display.get_display_handle(), share.get_context_handle());
        let layer = Rc::new(Self {
            ctx,
            display: display.clone(),
            consumer,
            gl,
            texture: Cell::new(0),
            texture_owned: Cell::new(false),
            fbo: Cell::new(0),
            stencil: RefCell::new(None),
            size: Cell::new((0, 0)),
            generation: Cell::new(0),
        });
        layer.resize(width.max(1), height.max(1));
        Ok(layer)
    }

    fn make_current(&self) -> Result<(), String> {
        // SAFETY: the shared EGL context is owned and driven strictly on the compositor thread.
        unsafe { self.ctx.make_current().map_err(|e| format!("make_current: {e}")) }
    }

    /// Current physical texture dimensions in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size.get()
    }

    /// Monotonic counter incremented whenever the underlying GL texture is recreated.
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// Transfers GL texture deletion ownership to the compositor (e.g. `GlesTexture::from_raw`),
    /// returning `(tex_id, (width, height))`. Calling this prevents `GlLayer` from double-deleting
    /// the texture on resize or drop.
    pub fn take_texture_ownership(&self) -> (u32, (u32, u32)) {
        self.texture_owned.set(false);
        (self.texture.get(), self.size.get())
    }

    /// (Re)creates the texture and FBO for a new size.
    pub fn resize(&self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.size.get() == (width, height) || self.make_current().is_err() {
            return;
        }
        let gl = &self.gl;
        // SAFETY: standard GLES2 object management on the current context.
        unsafe {
            if self.fbo.get() != 0 {
                gl.DeleteFramebuffers(1, &self.fbo.get());
                if self.texture_owned.get() && self.texture.get() != 0 {
                    gl.DeleteTextures(1, &self.texture.get());
                }
            }
            let (mut tex, mut fbo) = (0u32, 0u32);
            self.stencil.take();
            let stencil = Stencil::of(gl, (width, height));
            Stencil::tidy(gl);
            gl.GenTextures(1, &mut tex);
            gl.BindTexture(ffi::TEXTURE_2D, tex);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
            gl.TexImage2D(
                ffi::TEXTURE_2D,
                0,
                ffi::RGBA as i32,
                width as i32,
                height as i32,
                0,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                std::ptr::null(),
            );
            gl.GenFramebuffers(1, &mut fbo);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
            gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::COLOR_ATTACHMENT0, ffi::TEXTURE_2D, tex, 0);
            gl.FramebufferRenderbuffer(ffi::FRAMEBUFFER, ffi::STENCIL_ATTACHMENT, ffi::RENDERBUFFER, stencil.id);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
            self.texture.set(tex);
            self.texture_owned.set(true);
            self.fbo.set(fbo);
            self.stencil.replace(Some(stencil));
        }
        self.size.set((width, height));
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// A fence of the kernel after all that the current context has been told so far.
    fn fence(&self) -> Option<EGLFence> {
        let f = EGLFence::create(&self.display).ok().filter(EGLFence::is_native)?;
        // SAFETY: a plain GL call; the kernel's part of the fence appears with it.
        unsafe { self.gl.Flush() };
        EGLFence::import(&self.display, f.export().ok()?).ok()
    }

    fn make_consumer_current(&self) -> bool {
        use smithay::backend::egl::ffi::egl;
        let (dpy, ctx) = self.consumer;
        // SAFETY: the compositor's context lives on this thread.
        unsafe { egl::MakeCurrent(dpy, egl::NO_SURFACE, egl::NO_SURFACE, ctx) != 0 }
    }

    /// Renders with FemtoVG into the layer texture. The compositor's context waits for this
    /// work on the GPU (fence + `glWaitSync`); the CPU never blocks on the GPU here — a
    /// `glFinish` would stall the event loop (and the cursor) for as long as the GPU is busy with
    /// other programs' work.
    pub fn render(&self, renderer: &FemtoVGRenderer) -> Result<(), String> {
        // The compositor may still be drawing with the old picture: not a stroke over it before that
        // is done, or half of the new one is seen in it.
        let read = self.make_consumer_current().then(|| self.fence()).flatten();
        self.make_current()?;
        if let Some(f) = read {
            let _ = f.wait(&self.display);
        }
        // Another layer may have drawn with the stencil since.
        // SAFETY: plain GL calls on the current context; FemtoVG leaves the mask and the scissor so.
        unsafe {
            self.gl.BindFramebuffer(ffi::FRAMEBUFFER, self.fbo.get());
            self.gl.Disable(ffi::SCISSOR_TEST);
            self.gl.StencilMask(0xff);
            self.gl.ClearStencil(0);
            self.gl.Clear(ffi::STENCIL_BUFFER_BIT);
        }
        REDIRECT_FBO.store(self.fbo.get(), Ordering::Relaxed);
        let r = renderer.render().map_err(|e| format!("slint render: {e}"));
        REDIRECT_FBO.store(0, Ordering::Relaxed);
        let gl = &self.gl;
        // SAFETY: as above. The GPU need not write the stencil out to memory.
        unsafe {
            if gl.InvalidateFramebuffer.is_loaded() {
                gl.BindFramebuffer(ffi::FRAMEBUFFER, self.fbo.get());
                gl.InvalidateFramebuffer(ffi::FRAMEBUFFER, 1, &ffi::STENCIL_ATTACHMENT);
            }
        }
        // A fence of the kernel first: Mesa for Adreno lets `glWaitSync` from another context pass.
        if let Some(f) = self.fence() {
            if self.make_consumer_current() && f.wait(&self.display).is_ok() {
                return r;
            }
            self.make_current()?;
        }
        // SAFETY: plain GL/EGL calls; both contexts live on this (the compositor) thread.
        unsafe {
            if !gl.FenceSync.is_loaded() || !gl.WaitSync.is_loaded() {
                gl.Finish();
                return r;
            }
            let fence = gl.FenceSync(ffi::SYNC_GPU_COMMANDS_COMPLETE, 0);
            gl.Flush();
            let (dpy, ctx) = self.consumer;
            use smithay::backend::egl::ffi::egl;
            if fence.is_null() || egl::MakeCurrent(dpy, egl::NO_SURFACE, egl::NO_SURFACE, ctx) == 0 {
                if !fence.is_null() {
                    gl.DeleteSync(fence);
                }
                let _ = self.make_current();
                gl.Finish();
                return r;
            }
            // In the compositor's context: later draws wait for the layer on the GPU.
            gl.WaitSync(fence, 0, ffi::TIMEOUT_IGNORED);
            gl.DeleteSync(fence);
        }
        r
    }

    /// Waits until the GPU is done with the layer (measurements only).
    pub fn finish(&self) {
        if self.make_current().is_ok() {
            // SAFETY: plain GL call on the current context.
            unsafe { self.gl.Finish() };
        }
    }

    /// Reads the texture back as RGBA (top-down rows) — for tests and screenshots.
    pub fn read_rgba(&self) -> Result<Vec<u8>, String> {
        self.make_current()?;
        let (w, h) = self.size.get();
        let mut px = vec![0u8; (w * h * 4) as usize];
        // SAFETY: the FBO is complete and `px` is large enough.
        unsafe {
            self.gl.BindFramebuffer(ffi::FRAMEBUFFER, self.fbo.get());
            self.gl.ReadPixels(
                0,
                0,
                w as i32,
                h as i32,
                ffi::RGBA,
                ffi::UNSIGNED_BYTE,
                px.as_mut_ptr() as *mut c_void,
            );
            self.gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
        }
        // GL rows are bottom-up.
        let row = (w * 4) as usize;
        let mut flipped = Vec::with_capacity(px.len());
        for y in (0..h as usize).rev() {
            flipped.extend_from_slice(&px[y * row..(y + 1) * row]);
        }
        Ok(flipped)
    }

    /// The `OpenGLInterface` to give Slint's FemtoVG renderer for this layer.
    pub fn slint_interface(self: &Rc<Self>) -> LayerGl {
        LayerGl(self.clone())
    }
}

impl Drop for GlLayer {
    fn drop(&mut self) {
        let fbo = self.fbo.get();
        if fbo == 0 {
            return;
        }
        if self.make_current().is_ok() {
            // SAFETY: deleting GL objects owned by this layer while its shared context is current.
            unsafe {
                self.gl.DeleteFramebuffers(1, &fbo);
                if self.texture_owned.get() && self.texture.get() != 0 {
                    let tex = self.texture.get();
                    self.gl.DeleteTextures(1, &tex);
                }
                self.stencil.take();
                Stencil::tidy(&self.gl);
            }
        }
    }
}

/// Slint's view of the layer's GL context.
pub struct LayerGl(Rc<GlLayer>);

// SAFETY: get_proc_address forwards to EGL (or our hook, a valid extern fn).
unsafe impl OpenGLInterface for LayerGl {
    fn ensure_current(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.make_current().map_err(|e| e.into())
    }
    fn swap_buffers(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }
    fn resize(&self, width: NonZeroU32, height: NonZeroU32) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.0.resize(width.get(), height.get());
        Ok(())
    }
    fn get_proc_address(&self, name: &CStr) -> *const c_void {
        let n = name.to_str().unwrap_or("");
        if n == "glBindFramebuffer" {
            return bind_framebuffer_hook as *const c_void;
        }
        proc_address(n)
    }
}
