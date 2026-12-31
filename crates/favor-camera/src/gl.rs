//! A drawing context without a window for the thread that makes pictures, and small helpers over
//! OpenGL ES. With a context of the window given, textures are common to both.

use glow::HasContext;
use khronos_egl as egl;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;

type Egl = egl::DynamicInstance<egl::EGL1_4>;

/// The display and context of the window, from the thread that draws it.
#[derive(Clone, Copy)]
pub struct Shared {
    display: *mut c_void,
    context: *mut c_void,
}

// SAFETY: only handed to EGL, which takes them on any thread.
unsafe impl Send for Shared {}

fn load() -> Result<Egl, String> {
    // SAFETY: the library of the system, whose loading runs only its own start.
    unsafe { Egl::load_required() }.map_err(|e| format!("EGL: {e}"))
}

impl Shared {
    /// Of the context that is current on this thread.
    pub fn current() -> Option<Self> {
        let e = load().ok()?;
        let s = Self { display: e.get_current_display()?.as_ptr(), context: e.get_current_context()?.as_ptr() };
        std::mem::forget(e);
        Some(s)
    }
}

pub struct Gl {
    pub gl: glow::Context,
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
    /// Textures are common to the window.
    pub shared: bool,
    /// Ways to the video card with their lengths, one after the other: one that is still being
    /// read is not waited for. And the way back.
    up: [Buffer; 3],
    turn: Cell<usize>,
    down: Buffer,
}

type Buffer = (glow::Buffer, Cell<i32>);

impl Gl {
    pub fn new(shared: Option<Shared>) -> Result<Self, String> {
        let e = load()?;
        let err = |w: &'static str| move |x: egl::Error| format!("{w}: {x}");
        let display = match shared {
            // SAFETY: a display that the window has initialised and keeps.
            Some(s) => unsafe { egl::Display::from_ptr(s.display) },
            None => {
                const SURFACELESS: egl::Enum = 0x31DD;
                type Platform = extern "system" fn(egl::Enum, *mut c_void, *const isize) -> *mut c_void;
                let f = e.get_proc_address("eglGetPlatformDisplay").ok_or("eglGetPlatformDisplay")?;
                // SAFETY: the function has this signature by the standard.
                let f: Platform = unsafe { std::mem::transmute(f) };
                let d = f(SURFACELESS, std::ptr::null_mut(), std::ptr::null());
                if d.is_null() {
                    return Err("no display without a screen".into());
                }
                // SAFETY: just received from EGL.
                let d = unsafe { egl::Display::from_ptr(d) };
                e.initialize(d).map_err(err("eglInitialize"))?;
                d
            }
        };
        e.bind_api(egl::OPENGL_ES_API).map_err(err("eglBindAPI"))?;
        const ES3: egl::Int = 0x40;
        let config = e
            .choose_first_config(display, &[egl::RENDERABLE_TYPE, ES3, egl::SURFACE_TYPE, 0, egl::NONE])
            .map_err(err("eglChooseConfig"))?
            .ok_or("no configuration")?;
        // SAFETY: the context of the window lives as long as the program.
        let with = shared.map(|s| unsafe { egl::Context::from_ptr(s.context) });
        let attr = [egl::CONTEXT_MAJOR_VERSION, 3, egl::CONTEXT_MINOR_VERSION, 0, egl::NONE];
        let (context, common) = match e.create_context(display, config, with, &attr) {
            Ok(c) => (c, with.is_some()),
            Err(_) => (e.create_context(display, config, None, &attr).map_err(err("eglCreateContext"))?, false),
        };
        e.make_current(display, None, None, Some(context)).map_err(err("eglMakeCurrent"))?;
        // SAFETY: a context is current; the functions come from it.
        let gl = unsafe {
            glow::Context::from_loader_function(|n| e.get_proc_address(n).map_or(std::ptr::null(), |f| f as *const _))
        };
        // SAFETY: plain state of the fresh context.
        unsafe {
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            let vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(vao));
        }
        // Drawing into numbers with a fraction is an extra, though every real card has it.
        let ext = gl.supported_extensions();
        if !["GL_EXT_color_buffer_float", "GL_EXT_color_buffer_half_float"].iter().any(|x| ext.contains(*x)) {
            return Err("the video card draws no fractions".into());
        }
        // SAFETY: a context is current.
        let buffer = || unsafe { gl.create_buffer() }.map(|b| (b, Cell::new(0)));
        let (up, down) = ([buffer()?, buffer()?, buffer()?], buffer()?);
        Ok(Self { gl, egl: e, display, context, shared: common, up, turn: Cell::new(0), down })
    }

    pub fn name(&self) -> String {
        // SAFETY: a plain question.
        unsafe { self.gl.get_parameter_string(glow::RENDERER) }
    }
}

impl Drop for Gl {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// Bytes as they are, four in a texel.
    Bytes,
    Rgba8,
    /// Four numbers with a fraction.
    Half,
    Rgb16f,
    /// One byte, and two: brightness and colour of a finished picture.
    One,
    Two,
}

impl Store {
    fn of(self) -> (u32, u32, u32) {
        match self {
            Store::Bytes => (glow::RGBA8UI, glow::RGBA_INTEGER, glow::UNSIGNED_BYTE),
            Store::Rgba8 => (glow::RGBA8, glow::RGBA, glow::UNSIGNED_BYTE),
            Store::Half => (glow::RGBA16F, glow::RGBA, glow::HALF_FLOAT),
            Store::Rgb16f => (glow::RGB16F, glow::RGB, glow::FLOAT),
            Store::One => (glow::R8, glow::RED, glow::UNSIGNED_BYTE),
            Store::Two => (glow::RG8, glow::RG, glow::UNSIGNED_BYTE),
        }
    }
}

#[derive(Debug)]
pub struct Texture {
    pub id: glow::Texture,
    fb: Option<glow::Framebuffer>,
    pub w: u32,
    pub h: u32,
    store: Store,
    levels: u32,
}

impl Gl {
    pub fn texture(&self, w: u32, h: u32, store: Store, data: Option<&[u8]>) -> Result<Texture, String> {
        self.levels(w, h, store, data, 1)
    }

    /// A texture that can be seen from afar: `copies` draws the smaller ones.
    pub fn deep(&self, w: u32, h: u32, store: Store) -> Result<Texture, String> {
        // Nobody looks from farther away.
        self.levels(w, h, store, None, (32 - w.max(h).leading_zeros()).min(8))
    }

    /// The room is given once and for all. A texture that gets its smaller copies later moves to
    /// another place, and some drivers go on reading the old one.
    fn levels(&self, w: u32, h: u32, store: Store, data: Option<&[u8]>, levels: u32) -> Result<Texture, String> {
        let gl = &self.gl;
        let (inner, format, kind) = store.of();
        // SAFETY: `data` is as long as the picture (checked by the callers' sizes below).
        unsafe {
            let id = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(id));
            gl.tex_storage_2d(glow::TEXTURE_2D, levels as i32, inner, w as i32, h as i32);
            if data.is_some() {
                gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w as i32, h as i32, format, kind, glow::PixelUnpackData::Slice(data));
            }
            let f = if store == Store::Bytes { glow::NEAREST } else { glow::LINEAR } as i32;
            for (k, v) in [
                (glow::TEXTURE_MIN_FILTER, if levels > 1 { glow::LINEAR_MIPMAP_LINEAR as i32 } else { f }),
                (glow::TEXTURE_MAG_FILTER, f),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v);
            }
            let fb = if matches!(store, Store::Rgba8 | Store::Half) {
                let fb = gl.create_framebuffer()?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(id), 0);
                if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                    return Err(format!("no drawing into {store:?} {w}x{h}"));
                }
                Some(fb)
            } else {
                None
            };
            Ok(Texture { id, fb, w, h, store, levels })
        }
    }

    /// New contents for a texture of bytes, whose lines lie `stride` apart. They go through a
    /// buffer: the video card sorts them into its own order, for which a processor takes long.
    pub fn fill(&self, t: &Texture, data: &[u8], stride: usize) {
        let (_, format, kind) = t.store.of();
        let bytes = match t.store {
            Store::One => 1,
            Store::Two => 2,
            _ => 4,
        };
        let (line, h) = (t.w as usize * bytes, t.h as usize);
        let some = stride.min(line);
        assert!(matches!(t.store, Store::Bytes | Store::One | Store::Two) && data.len() >= stride * (h - 1) + some);
        let gl = &self.gl;
        // SAFETY: the lengths were checked; the buffer is as long as the texture.
        unsafe {
            let turn = (self.turn.get() + 1) % self.up.len();
            self.turn.set(turn);
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(self.up[turn].0));
            let len = (line * h) as i32;
            if self.up[turn].1.replace(len) != len {
                gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, len, glow::STREAM_DRAW);
            }
            let to = gl.map_buffer_range(glow::PIXEL_UNPACK_BUFFER, 0, len, glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT);
            if to.is_null() {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                return;
            }
            if stride == line && data.len() >= line * h {
                std::ptr::copy_nonoverlapping(data.as_ptr(), to, line * h);
            } else {
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(data.as_ptr().add(y * stride), to.add(y * line), some);
                }
            }
            gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
            gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, t.w as i32, t.h as i32, format, kind, glow::PixelUnpackData::BufferOffset(0));
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        }
    }

    /// The memory of a frame as a texture, without a copy; `None` where the card cannot read it.
    pub fn import(&self, fd: std::os::fd::RawFd, at: u32, stride: u32, (w, h): (u32, u32), store: Store) -> Option<Texture> {
        type Create = extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> *mut c_void;
        type Destroy = extern "system" fn(*mut c_void, *mut c_void) -> u32;
        type Target = extern "system" fn(u32, *mut c_void);
        let f = |n| self.egl.get_proc_address(n);
        let (c, d, t) = (f("eglCreateImageKHR")?, f("eglDestroyImageKHR")?, f("glEGLImageTargetTexture2DOES")?);
        // SAFETY: the functions have these signatures by their extensions.
        let (create, destroy, target): (Create, Destroy, Target) = unsafe { (std::mem::transmute(c), std::mem::transmute(d), std::mem::transmute(t)) };
        let code = i32::from_le_bytes(match store {
            Store::One => *b"R8  ",
            Store::Two => *b"GR88",
            _ => return None,
        });
        // Width, height, format, file, place and stride of the one plane.
        let attr = [0x3057, w as i32, 0x3056, h as i32, 0x3271, code, 0x3272, fd, 0x3273, at as i32, 0x3274, stride as i32, egl::NONE];
        const DMA_BUF: u32 = 0x3270;
        let image = create(self.display.as_ptr(), std::ptr::null_mut(), DMA_BUF, std::ptr::null_mut(), attr.as_ptr());
        if image.is_null() {
            return None;
        }
        let gl = &self.gl;
        // SAFETY: a context is current; the texture keeps the memory after the image goes.
        unsafe {
            while gl.get_error() != glow::NO_ERROR {}
            let id = gl.create_texture().ok();
            gl.bind_texture(glow::TEXTURE_2D, id);
            target(glow::TEXTURE_2D, image);
            let good = gl.get_error() == glow::NO_ERROR;
            destroy(self.display.as_ptr(), image);
            let id = id?;
            if !good {
                gl.delete_texture(id);
                return None;
            }
            for (k, v) in [(glow::TEXTURE_MIN_FILTER, glow::LINEAR), (glow::TEXTURE_MAG_FILTER, glow::LINEAR), (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE), (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE)] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
            }
            Some(Texture { id, fb: None, w, h, store, levels: 1 })
        }
    }

    /// New contents for a texture of colours.
    pub fn put(&self, t: &Texture, rgba: &[u8]) {
        assert!(t.store == Store::Rgba8 && rgba.len() >= (t.w * t.h * 4) as usize);
        // SAFETY: the length was checked.
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
            self.gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, t.w as i32, t.h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(rgba)));
        }
    }

    /// RGBA of a rectangle, the top row first.
    pub fn read(&self, t: &Texture, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
        let gl = &self.gl;
        let len = (w * h * 4) as usize;
        // Through a buffer the processor can read quickly; the memory of pictures is not.
        // SAFETY: the buffer has room for the whole rectangle and is mapped with its length.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, t.fb);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(self.down.0));
            if self.down.1.get() < len as i32 {
                self.down.1.set(len as i32);
                gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, len as i32, glow::STREAM_READ);
            }
            gl.read_pixels(x as i32, y as i32, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::BufferOffset(0));
            let from = gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, len as i32, glow::MAP_READ_BIT);
            let out = if from.is_null() { vec![0; len] } else { std::slice::from_raw_parts(from, len).to_vec() };
            gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            out
        }
    }

    /// Four numbers a pixel.
    pub fn read_f32(&self, t: &Texture) -> Vec<f32> {
        let mut out = vec![0u8; (t.w * t.h * 16) as usize];
        // SAFETY: room for the whole texture.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, t.fb);
            self.gl.read_pixels(0, 0, t.w as i32, t.h as i32, glow::RGBA, glow::FLOAT, glow::PixelPackData::Slice(Some(&mut out)));
        }
        out.chunks_exact(4).map(|b| f32::from_ne_bytes(b.try_into().unwrap())).collect()
    }

    pub fn free(&self, t: Texture) {
        // SAFETY: the texture is given up here.
        unsafe {
            if let Some(f) = t.fb {
                self.gl.delete_framebuffer(f);
            }
            self.gl.delete_texture(t.id);
        }
    }

    pub fn program(&self, fragment: &str) -> Result<Program, String> {
        const CORNERS: &str = "#version 300 es
void main() { gl_Position = vec4(vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0); }";
        let gl = &self.gl;
        // SAFETY: plain building of a program from our own text.
        unsafe {
            let p = gl.create_program()?;
            for (kind, text) in [(glow::VERTEX_SHADER, CORNERS), (glow::FRAGMENT_SHADER, fragment)] {
                let s = gl.create_shader(kind)?;
                gl.shader_source(s, text);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    return Err(gl.get_shader_info_log(s));
                }
                gl.attach_shader(p, s);
                gl.delete_shader(s);
            }
            gl.link_program(p);
            if !gl.get_program_link_status(p) {
                return Err(gl.get_program_info_log(p));
            }
            Ok(Program { id: p, places: HashMap::new().into() })
        }
    }

    /// Draws the whole of `to` with a program.
    pub fn draw(&self, p: &Program, to: &Texture, inputs: &[(&str, &Texture)], values: &[(&str, V)]) {
        self.draw_on(p, to.fb, (to.w, to.h), inputs, values);
    }

    /// Draws two textures of one size at once.
    pub fn draw_both(&self, p: &Program, to: [&Texture; 2], inputs: &[(&str, &Texture)], values: &[(&str, V)]) -> Result<(), String> {
        let gl = &self.gl;
        // SAFETY: the buffer lives for this drawing only.
        unsafe {
            let fb = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
            for (i, t) in to.iter().enumerate() {
                gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0 + i as u32, glow::TEXTURE_2D, Some(t.id), 0);
            }
            gl.draw_buffers(&[glow::COLOR_ATTACHMENT0, glow::COLOR_ATTACHMENT1]);
            self.draw_on(p, Some(fb), (to[0].w, to[0].h), inputs, values);
            gl.delete_framebuffer(fb);
        }
        Ok(())
    }

    /// Draws the smaller copies of a deep texture anew.
    pub fn copies(&self, t: &Texture) {
        assert!(t.levels > 1);
        // SAFETY: a texture of ours.
        unsafe {
            self.gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
            self.gl.generate_mipmap(glow::TEXTURE_2D);
        }
    }

    /// The mean of the first number of all pixels.
    pub fn mean(&self, t: &Texture) -> f32 {
        let v = self.read_f32(t);
        let some = v.iter().step_by(4 * 7);
        let n = some.len().max(1);
        some.sum::<f32>() / n as f32
    }

    fn draw_on(&self, p: &Program, fb: Option<glow::Framebuffer>, size: (u32, u32), inputs: &[(&str, &Texture)], values: &[(&str, V)]) {
        let gl = &self.gl;
        // SAFETY: plain drawing with objects of this context.
        unsafe {
            gl.use_program(Some(p.id));
            for (i, (n, t)) in inputs.iter().enumerate() {
                gl.active_texture(glow::TEXTURE0 + i as u32);
                gl.bind_texture(glow::TEXTURE_2D, Some(t.id));
                gl.uniform_1_i32(p.place(gl, n).as_ref(), i as i32);
            }
            gl.active_texture(glow::TEXTURE0);
            for (n, v) in values {
                let at = p.place(gl, n);
                let at = at.as_ref();
                match v {
                    V::I(a) => gl.uniform_1_i32(at, *a),
                    V::I2(a, b) => gl.uniform_2_i32(at, *a, *b),
                    V::F(a) => gl.uniform_1_f32(at, *a),
                    V::F2(a) => gl.uniform_2_f32(at, a[0], a[1]),
                    V::F3(a) => gl.uniform_3_f32(at, a[0], a[1], a[2]),
                    V::F4(a) => gl.uniform_4_f32(at, a[0], a[1], a[2], a[3]),
                    // Ours go row by row.
                    V::M3(a) => gl.uniform_matrix_3_f32_slice(at, true, a),
                }
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, fb);
            // All of it is drawn anew: what was there need not be fetched.
            gl.invalidate_framebuffer(glow::FRAMEBUFFER, &[glow::COLOR_ATTACHMENT0]);
            gl.viewport(0, 0, size.0 as i32, size.1 as i32);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            debug_assert_eq!(gl.get_error(), 0);
        }
    }

    /// Waits until everything asked for is drawn.
    pub fn finish(&self) {
        // SAFETY: a plain call.
        unsafe { self.gl.finish() }
    }
}

pub enum V {
    I(i32),
    I2(i32, i32),
    F(f32),
    F2([f32; 2]),
    F3([f32; 3]),
    F4([f32; 4]),
    M3([f32; 9]),
}

pub struct Program {
    id: glow::Program,
    places: std::cell::RefCell<HashMap<String, Option<glow::UniformLocation>>>,
}

impl Program {
    fn place(&self, gl: &glow::Context, name: &str) -> Option<glow::UniformLocation> {
        let mut p = self.places.borrow_mut();
        if let Some(l) = p.get(name) {
            return l.clone();
        }
        // SAFETY: a plain question.
        let l = unsafe { gl.get_uniform_location(self.id, name) };
        p.insert(name.into(), l.clone());
        l
    }
}
