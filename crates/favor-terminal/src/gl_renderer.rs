//! OpenGL GPU renderer for `slint::Window::set_rendering_notifier` (FemtoVG backend).
//!
//! Uses a single RGBA8 shelf-packed glyph atlas (both swash alpha masks and color emoji +
//! procedural box-drawing) and draws the entire terminal viewport (background, cells, selection,
//! search highlights, glyphs, decorations, and animated 4-corner cursor/trail) in a single
//! batched quad pass. Saves and restores OpenGL state so FemtoVG renders UI chrome cleanly on top.

use crate::font::{FontEngine, GlyphKey};
use crate::palette::Palette;
use crate::render::RenderOverlays;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::Term;
use alacritty_terminal::vte::ansi::CursorShape;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_void};

type GLenum = c_uint;
type GLuint = c_uint;
type GLint = c_int;
type GLsizei = c_int;
type GLboolean = u8;
type GLfloat = f32;
type GLsizeiptr = isize;

const GL_TRIANGLES: GLenum = 0x0004;
const GL_ONE_MINUS_SRC_ALPHA: GLenum = 0x0303;
const GL_ONE: GLenum = 0x0001;
const GL_BLEND: GLenum = 0x0BE2;
const GL_BLEND_DST_RGB: GLenum = 0x80C8;
const GL_BLEND_SRC_RGB: GLenum = 0x80C9;
const GL_BLEND_DST_ALPHA: GLenum = 0x80CA;
const GL_BLEND_SRC_ALPHA: GLenum = 0x80CB;
const GL_SCISSOR_TEST: GLenum = 0x0C11;
const GL_SCISSOR_BOX: GLenum = 0x0C10;
const GL_VIEWPORT: GLenum = 0x0BA2;
const GL_TEXTURE_2D: GLenum = 0x0DE1;
const GL_UNSIGNED_BYTE: GLenum = 0x1401;
const GL_FLOAT: GLenum = 0x1406;
const GL_RGBA: GLenum = 0x1908;
const GL_VERSION: GLenum = 0x1F02;
const GL_NEAREST: GLint = 0x2600;
const GL_CLAMP_TO_EDGE: GLint = 0x812F;
const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
const GL_TEXTURE0: GLenum = 0x84C0;
const GL_ACTIVE_TEXTURE: GLenum = 0x84E0;
const GL_ARRAY_BUFFER: GLenum = 0x8892;
const GL_ARRAY_BUFFER_BINDING: GLenum = 0x8894;
const GL_STREAM_DRAW: GLenum = 0x88E0;
const GL_FRAGMENT_SHADER: GLenum = 0x8B30;
const GL_VERTEX_SHADER: GLenum = 0x8B31;
const GL_COMPILE_STATUS: GLenum = 0x8B81;
const GL_LINK_STATUS: GLenum = 0x8B82;
const GL_CURRENT_PROGRAM: GLenum = 0x8B8D;
const GL_TEXTURE_BINDING_2D: GLenum = 0x8069;
const GL_VERTEX_ARRAY_BINDING: GLenum = 0x85B5;
const GL_UNPACK_ALIGNMENT: GLenum = 0x0CF5;

const ATLAS_SIZE: u32 = 1024;
/// Floats per vertex: x, y, u, v, r, g, b, a, mode.
const FLOATS_PER_VERTEX: usize = 9;

/// Dynamically loaded OpenGL ES 2.0 / OpenGL 3.0+ function table.
#[allow(non_snake_case)]
struct GlFns {
    glGetString: unsafe extern "C" fn(GLenum) -> *const u8,
    glGetIntegerv: unsafe extern "C" fn(GLenum, *mut GLint),
    glIsEnabled: unsafe extern "C" fn(GLenum) -> GLboolean,
    glEnable: unsafe extern "C" fn(GLenum),
    glDisable: unsafe extern "C" fn(GLenum),
    glViewport: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei),
    glScissor: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei),
    glBlendFuncSeparate: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLenum),
    glPixelStorei: unsafe extern "C" fn(GLenum, GLint),
    glCreateShader: unsafe extern "C" fn(GLenum) -> GLuint,
    glShaderSource: unsafe extern "C" fn(GLuint, GLsizei, *const *const c_char, *const GLint),
    glCompileShader: unsafe extern "C" fn(GLuint),
    glGetShaderiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    glDeleteShader: unsafe extern "C" fn(GLuint),
    glCreateProgram: unsafe extern "C" fn() -> GLuint,
    glAttachShader: unsafe extern "C" fn(GLuint, GLuint),
    glLinkProgram: unsafe extern "C" fn(GLuint),
    glGetProgramiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    glDeleteProgram: unsafe extern "C" fn(GLuint),
    glUseProgram: unsafe extern "C" fn(GLuint),
    glGetAttribLocation: unsafe extern "C" fn(GLuint, *const c_char) -> GLint,
    glGetUniformLocation: unsafe extern "C" fn(GLuint, *const c_char) -> GLint,
    glUniform1f: unsafe extern "C" fn(GLint, GLfloat),
    glUniform2f: unsafe extern "C" fn(GLint, GLfloat, GLfloat),
    glUniform1i: unsafe extern "C" fn(GLint, GLint),
    glGenBuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    glBindBuffer: unsafe extern "C" fn(GLenum, GLuint),
    glBufferData: unsafe extern "C" fn(GLenum, GLsizeiptr, *const c_void, GLenum),
    glDeleteBuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    glEnableVertexAttribArray: unsafe extern "C" fn(GLuint),
    glDisableVertexAttribArray: unsafe extern "C" fn(GLuint),
    glVertexAttribPointer:
        unsafe extern "C" fn(GLuint, GLint, GLenum, GLboolean, GLsizei, *const c_void),
    glGenTextures: unsafe extern "C" fn(GLsizei, *mut GLuint),
    glBindTexture: unsafe extern "C" fn(GLenum, GLuint),
    glTexParameteri: unsafe extern "C" fn(GLenum, GLenum, GLint),
    glTexImage2D: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLint,
        GLenum,
        GLenum,
        *const c_void,
    ),
    glTexSubImage2D: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLenum,
        GLenum,
        *const c_void,
    ),
    glDeleteTextures: unsafe extern "C" fn(GLsizei, *const GLuint),
    glActiveTexture: unsafe extern "C" fn(GLenum),
    glDrawArrays: unsafe extern "C" fn(GLenum, GLint, GLsizei),
    // Optional VAO functions (required on desktop GL 3.2+ Core, optional on GLES 2.0).
    glGenVertexArrays: Option<unsafe extern "C" fn(GLsizei, *mut GLuint)>,
    glBindVertexArray: Option<unsafe extern "C" fn(GLuint)>,
    glDeleteVertexArrays: Option<unsafe extern "C" fn(GLsizei, *const GLuint)>,
}

impl GlFns {
    #[allow(clippy::missing_transmute_annotations)]
    fn load(get_proc: &dyn Fn(&CStr) -> *const c_void) -> Option<Self> {
        macro_rules! load_fn {
            ($name:literal) => {{
                let cstr = CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes()).ok()?;
                let ptr = get_proc(cstr);
                if ptr.is_null() {
                    return None;
                }
                // SAFETY: OpenGL entry points loaded via `get_proc_address` match the C ABI signature.
                unsafe { std::mem::transmute(ptr) }
            }};
        }
        macro_rules! load_opt {
            ($name:literal) => {{
                CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes())
                    .ok()
                    .map(|cstr| get_proc(cstr))
                    .filter(|p| !p.is_null())
                    // SAFETY: Verified non-null GL proc pointer matching C ABI signature.
                    .map(|p| unsafe { std::mem::transmute(p) })
            }};
        }

        Some(Self {
            glGetString: load_fn!("glGetString"),
            glGetIntegerv: load_fn!("glGetIntegerv"),
            glIsEnabled: load_fn!("glIsEnabled"),
            glEnable: load_fn!("glEnable"),
            glDisable: load_fn!("glDisable"),
            glViewport: load_fn!("glViewport"),
            glScissor: load_fn!("glScissor"),
            glBlendFuncSeparate: load_fn!("glBlendFuncSeparate"),
            glPixelStorei: load_fn!("glPixelStorei"),
            glCreateShader: load_fn!("glCreateShader"),
            glShaderSource: load_fn!("glShaderSource"),
            glCompileShader: load_fn!("glCompileShader"),
            glGetShaderiv: load_fn!("glGetShaderiv"),
            glDeleteShader: load_fn!("glDeleteShader"),
            glCreateProgram: load_fn!("glCreateProgram"),
            glAttachShader: load_fn!("glAttachShader"),
            glLinkProgram: load_fn!("glLinkProgram"),
            glGetProgramiv: load_fn!("glGetProgramiv"),
            glDeleteProgram: load_fn!("glDeleteProgram"),
            glUseProgram: load_fn!("glUseProgram"),
            glGetAttribLocation: load_fn!("glGetAttribLocation"),
            glGetUniformLocation: load_fn!("glGetUniformLocation"),
            glUniform1f: load_fn!("glUniform1f"),
            glUniform2f: load_fn!("glUniform2f"),
            glUniform1i: load_fn!("glUniform1i"),
            glGenBuffers: load_fn!("glGenBuffers"),
            glBindBuffer: load_fn!("glBindBuffer"),
            glBufferData: load_fn!("glBufferData"),
            glDeleteBuffers: load_fn!("glDeleteBuffers"),
            glEnableVertexAttribArray: load_fn!("glEnableVertexAttribArray"),
            glDisableVertexAttribArray: load_fn!("glDisableVertexAttribArray"),
            glVertexAttribPointer: load_fn!("glVertexAttribPointer"),
            glGenTextures: load_fn!("glGenTextures"),
            glBindTexture: load_fn!("glBindTexture"),
            glTexParameteri: load_fn!("glTexParameteri"),
            glTexImage2D: load_fn!("glTexImage2D"),
            glTexSubImage2D: load_fn!("glTexSubImage2D"),
            glDeleteTextures: load_fn!("glDeleteTextures"),
            glActiveTexture: load_fn!("glActiveTexture"),
            glDrawArrays: load_fn!("glDrawArrays"),
            glGenVertexArrays: load_opt!("glGenVertexArrays"),
            glBindVertexArray: load_opt!("glBindVertexArray"),
            glDeleteVertexArrays: load_opt!("glDeleteVertexArrays"),
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct AtlasEntry {
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    is_color: bool,
}

/// GPU glyph atlas + batched quad OpenGL renderer.
pub struct GlRenderer {
    gl: GlFns,
    program: GLuint,
    vbo: GLuint,
    vao: GLuint,
    atlas_tex: GLuint,
    loc_pos: GLuint,
    loc_uv: GLuint,
    loc_color: GLuint,
    loc_mode: GLuint,
    loc_viewport: GLint,
    loc_atlas: GLint,
    loc_bottom_radius: GLint,
    atlas_x: u32,
    atlas_y: u32,
    shelf_h: u32,
    glyphs: HashMap<GlyphKey, AtlasEntry>,
    font_epoch: u64,
    verts: Vec<f32>,
}

impl GlRenderer {
    /// Initializes OpenGL shaders, VBO/VAO, and glyph atlas texture inside an active GL context.
    pub fn new(get_proc: &dyn Fn(&CStr) -> *const c_void) -> Option<Self> {
        let gl = GlFns::load(get_proc)?;

        // Detect GLES vs desktop GL so the right GLSL header is compiled.
        let is_gles = {
            // SAFETY: GL context is current during RenderingSetup.
            let p = unsafe { (gl.glGetString)(GL_VERSION) };
            if p.is_null() {
                false
            } else {
                // SAFETY: `glGetString` returns a valid NUL-terminated static string.
                unsafe { CStr::from_ptr(p as *const c_char) }
                    .to_string_lossy()
                    .contains("OpenGL ES")
            }
        };

        let (vs_src, fs_src) = if is_gles {
            (
                "precision mediump float;
                attribute vec2 a_pos;
                attribute vec2 a_uv;
                attribute vec4 a_color;
                attribute float a_mode;
                uniform vec2 u_viewport;
                varying vec2 v_pos;
                varying vec2 v_uv;
                varying vec4 v_color;
                varying float v_mode;
                void main() {
                    vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
                    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
                    v_pos = a_pos;
                    v_uv = a_uv;
                    v_color = a_color;
                    v_mode = a_mode;
                }",
                "precision mediump float;
                uniform sampler2D u_atlas;
                uniform vec2 u_viewport;
                uniform float u_bottom_radius;
                varying vec2 v_pos;
                varying vec2 v_uv;
                varying vec4 v_color;
                varying float v_mode;
                float bottom_corner_mask(vec2 pos, vec2 win_size, float r) {
                    if (r <= 0.5) {
                        return 1.0;
                    }
                    float rad = min(r, 0.5 * min(win_size.x, win_size.y));
                    float cy = win_size.y - rad;
                    if (pos.y <= cy) {
                        return 1.0;
                    }
                    if (pos.x < rad) {
                        float d = length(pos - vec2(rad, cy)) - rad;
                        return 1.0 - smoothstep(-0.75, 0.75, d);
                    }
                    float cx_r = win_size.x - rad;
                    if (pos.x > cx_r) {
                        float d = length(pos - vec2(cx_r, cy)) - rad;
                        return 1.0 - smoothstep(-0.75, 0.75, d);
                    }
                    return 1.0;
                }
                void main() {
                    vec4 col;
                    if (v_mode < 0.5) {
                        col = vec4(v_color.rgb * v_color.a, v_color.a);
                    } else if (v_mode < 1.5) {
                        float a = texture2D(u_atlas, v_uv).a * v_color.a;
                        col = vec4(v_color.rgb * a, a);
                    } else {
                        vec4 t = texture2D(u_atlas, v_uv);
                        float a = t.a * v_color.a;
                        col = vec4(t.rgb * a, a);
                    }
                    col *= bottom_corner_mask(v_pos, u_viewport, u_bottom_radius);
                    gl_FragColor = col;
                }",
            )
        } else {
            (
                "#version 150 core
                in vec2 a_pos;
                in vec2 a_uv;
                in vec4 a_color;
                in float a_mode;
                uniform vec2 u_viewport;
                out vec2 v_pos;
                out vec2 v_uv;
                out vec4 v_color;
                out float v_mode;
                void main() {
                    vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
                    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
                    v_pos = a_pos;
                    v_uv = a_uv;
                    v_color = a_color;
                    v_mode = a_mode;
                }",
                "#version 150 core
                uniform sampler2D u_atlas;
                uniform vec2 u_viewport;
                uniform float u_bottom_radius;
                in vec2 v_pos;
                in vec2 v_uv;
                in vec4 v_color;
                in float v_mode;
                out vec4 frag_color;
                float bottom_corner_mask(vec2 pos, vec2 win_size, float r) {
                    if (r <= 0.5) {
                        return 1.0;
                    }
                    float rad = min(r, 0.5 * min(win_size.x, win_size.y));
                    float cy = win_size.y - rad;
                    if (pos.y <= cy) {
                        return 1.0;
                    }
                    if (pos.x < rad) {
                        float d = length(pos - vec2(rad, cy)) - rad;
                        return 1.0 - smoothstep(-0.75, 0.75, d);
                    }
                    float cx_r = win_size.x - rad;
                    if (pos.x > cx_r) {
                        float d = length(pos - vec2(cx_r, cy)) - rad;
                        return 1.0 - smoothstep(-0.75, 0.75, d);
                    }
                    return 1.0;
                }
                void main() {
                    vec4 col;
                    if (v_mode < 0.5) {
                        col = vec4(v_color.rgb * v_color.a, v_color.a);
                    } else if (v_mode < 1.5) {
                        float a = texture(u_atlas, v_uv).a * v_color.a;
                        col = vec4(v_color.rgb * a, a);
                    } else {
                        vec4 t = texture(u_atlas, v_uv);
                        float a = t.a * v_color.a;
                        col = vec4(t.rgb * a, a);
                    }
                    col *= bottom_corner_mask(v_pos, u_viewport, u_bottom_radius);
                    frag_color = col;
                }",
            )
        };

        let vs = compile_shader(&gl, GL_VERTEX_SHADER, vs_src)?;
        let fs = compile_shader(&gl, GL_FRAGMENT_SHADER, fs_src)?;
        // SAFETY: Valid shader objects in active GL context.
        let program = unsafe {
            let p = (gl.glCreateProgram)();
            (gl.glAttachShader)(p, vs);
            (gl.glAttachShader)(p, fs);
            (gl.glLinkProgram)(p);
            (gl.glDeleteShader)(vs);
            (gl.glDeleteShader)(fs);
            let mut ok = 0;
            (gl.glGetProgramiv)(p, GL_LINK_STATUS, &mut ok);
            if ok == 0 {
                (gl.glDeleteProgram)(p);
                return None;
            }
            p
        };

        let loc_pos = attrib_loc(&gl, program, "a_pos")?;
        let loc_uv = attrib_loc(&gl, program, "a_uv")?;
        let loc_color = attrib_loc(&gl, program, "a_color")?;
        let loc_mode = attrib_loc(&gl, program, "a_mode")?;
        let loc_viewport = uniform_loc(&gl, program, "u_viewport")?;
        let loc_atlas = uniform_loc(&gl, program, "u_atlas")?;
        let loc_bottom_radius = uniform_loc(&gl, program, "u_bottom_radius")?;

        let mut vbo = 0u32;
        let mut vao = 0u32;
        let mut atlas_tex = 0u32;

        // SAFETY: GL context is current; allocate VBO, optional VAO, and RGBA8 atlas texture.
        unsafe {
            (gl.glGenBuffers)(1, &mut vbo);
            if let Some(gen_vao) = gl.glGenVertexArrays {
                gen_vao(1, &mut vao);
            }
            (gl.glGenTextures)(1, &mut atlas_tex);
            let mut prev_tex = 0;
            (gl.glGetIntegerv)(GL_TEXTURE_BINDING_2D, &mut prev_tex);
            (gl.glBindTexture)(GL_TEXTURE_2D, atlas_tex);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            let empty = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
            (gl.glTexImage2D)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA as GLint,
                ATLAS_SIZE as GLsizei,
                ATLAS_SIZE as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                empty.as_ptr() as *const c_void,
            );
            (gl.glBindTexture)(GL_TEXTURE_2D, prev_tex as GLuint);
        }

        Some(Self {
            gl,
            program,
            vbo,
            vao,
            atlas_tex,
            loc_pos,
            loc_uv,
            loc_color,
            loc_mode,
            loc_viewport,
            loc_atlas,
            loc_bottom_radius,
            atlas_x: 1,
            atlas_y: 1,
            shelf_h: 0,
            glyphs: HashMap::new(),
            font_epoch: 0,
            verts: Vec::with_capacity(65_536),
        })
    }

    /// Releases all OpenGL objects during `RenderingState::RenderingTeardown`.
    pub fn teardown(&mut self) {
        // SAFETY: GL context is current during RenderingTeardown.
        unsafe {
            if self.atlas_tex != 0 {
                (self.gl.glDeleteTextures)(1, &self.atlas_tex);
                self.atlas_tex = 0;
            }
            if self.vbo != 0 {
                (self.gl.glDeleteBuffers)(1, &self.vbo);
                self.vbo = 0;
            }
            if self.vao != 0 {
                if let Some(del_vao) = self.gl.glDeleteVertexArrays {
                    del_vao(1, &self.vao);
                }
                self.vao = 0;
            }
            if self.program != 0 {
                (self.gl.glDeleteProgram)(self.program);
                self.program = 0;
            }
        }
    }

    /// Renders the terminal viewport at `(vp_x, vp_y, vp_w, vp_h)` in physical window pixels
    /// (top-left origin) inside a `win_w x win_h` framebuffer, masking bottom corners with
    /// `bottom_radius_px` so the EGL surface leaves rounded bottom corners strictly transparent
    /// (premultiplied RGBA).
    #[allow(clippy::too_many_arguments)]
    pub fn render<T: EventListener>(
        &mut self,
        term: &Term<T>,
        palette: &Palette,
        fonts: &mut FontEngine,
        win_w: u32,
        win_h: u32,
        vp_x: f32,
        vp_y: f32,
        vp_w: f32,
        vp_h: f32,
        bottom_radius_px: f32,
        overlays: &RenderOverlays<'_>,
    ) {
        if self.program == 0 || win_w == 0 || win_h == 0 || vp_w <= 1.0 || vp_h <= 1.0 {
            return;
        }

        if self.font_epoch != fonts.epoch() {
            self.reset_atlas();
            self.font_epoch = fonts.epoch();
        }

        // Save GL state touched by our pass so FemtoVG resumes cleanly.
        let mut prev_program = 0;
        let mut prev_vbo = 0;
        let mut prev_vao = 0;
        let mut prev_tex = 0;
        let mut prev_active_tex = 0;
        let mut prev_viewport = [0i32; 4];
        let mut prev_scissor = [0i32; 4];
        let mut prev_unpack = 4;
        let mut prev_blend_src_rgb = GL_ONE as GLint;
        let mut prev_blend_dst_rgb = GL_ONE_MINUS_SRC_ALPHA as GLint;
        let mut prev_blend_src_alpha = GL_ONE as GLint;
        let mut prev_blend_dst_alpha = GL_ONE_MINUS_SRC_ALPHA as GLint;
        // SAFETY: Querying current GL state inside active GL context.
        let (prev_blend, prev_scissor_on) = unsafe {
            (self.gl.glGetIntegerv)(GL_CURRENT_PROGRAM, &mut prev_program);
            (self.gl.glGetIntegerv)(GL_ARRAY_BUFFER_BINDING, &mut prev_vbo);
            if self.gl.glBindVertexArray.is_some() {
                (self.gl.glGetIntegerv)(GL_VERTEX_ARRAY_BINDING, &mut prev_vao);
            }
            (self.gl.glGetIntegerv)(GL_ACTIVE_TEXTURE, &mut prev_active_tex);
            (self.gl.glActiveTexture)(GL_TEXTURE0);
            (self.gl.glGetIntegerv)(GL_TEXTURE_BINDING_2D, &mut prev_tex);
            (self.gl.glGetIntegerv)(GL_VIEWPORT, prev_viewport.as_mut_ptr());
            (self.gl.glGetIntegerv)(GL_SCISSOR_BOX, prev_scissor.as_mut_ptr());
            (self.gl.glGetIntegerv)(GL_UNPACK_ALIGNMENT, &mut prev_unpack);
            (self.gl.glGetIntegerv)(GL_BLEND_SRC_RGB, &mut prev_blend_src_rgb);
            (self.gl.glGetIntegerv)(GL_BLEND_DST_RGB, &mut prev_blend_dst_rgb);
            (self.gl.glGetIntegerv)(GL_BLEND_SRC_ALPHA, &mut prev_blend_src_alpha);
            (self.gl.glGetIntegerv)(GL_BLEND_DST_ALPHA, &mut prev_blend_dst_alpha);
            (
                (self.gl.glIsEnabled)(GL_BLEND) != 0,
                (self.gl.glIsEnabled)(GL_SCISSOR_TEST) != 0,
            )
        };

        // Bind our glyph atlas texture for any on-demand uploads during batch building.
        // SAFETY: Active GL context, unit 0 selected above.
        unsafe {
            (self.gl.glBindTexture)(GL_TEXTURE_2D, self.atlas_tex);
            (self.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
        }

        self.verts.clear();

        // Viewport background with configured transparency.
        let bg_c = rgba_f(palette.bg, palette.bg_alpha);
        push_rect(&mut self.verts, vp_x, vp_y, vp_w, vp_h, bg_c);

        let metrics = fonts.metrics();
        let cw = metrics.cell_w as f32;
        let ch = metrics.cell_h as f32;
        let pad = overlays.pad_px as f32;
        let grid_rows = term.screen_lines();
        let grid_cols = term.columns();
        let display_offset = term.grid().display_offset();
        let selection = term.selection.as_ref().and_then(|s| s.to_range(term));
        let term_colors = term.renderable_content().colors;

        for row_idx in 0..grid_rows {
            let y0 = vp_y + pad + (row_idx as f32) * ch + overlays.scroll_px_offset;
            let grid_line = Line(row_idx as i32 - display_offset as i32);
            let grid_row = &term.grid()[grid_line];

            for col_idx in 0..grid_cols {
                let cell = &grid_row[Column(col_idx)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let wide = cell.flags.contains(Flags::WIDE_CHAR);
                let cell_w = if wide { cw * 2.0 } else { cw };
                let x0 = vp_x + pad + (col_idx as f32) * cw;
                let pt = Point::new(grid_line, Column(col_idx));

                let (fg_rgb, explicit_bg) =
                    palette.cell_colors(cell.fg, cell.bg, cell.flags, term_colors);

                if let Some(bg) = explicit_bg {
                    push_rect(&mut self.verts, x0, y0, cell_w, ch, rgba_f(bg, 255));
                }
                if let Some(sel) = selection {
                    if sel.contains(pt) {
                        push_rect(&mut self.verts, x0, y0, cell_w, ch, rgba4_f(palette.selection_bg));
                    }
                }
                let (is_match, is_active) = overlays.search.cell_highlight(pt);
                if is_match {
                    let c = if is_active {
                        palette.search_active_bg
                    } else {
                        palette.search_bg
                    };
                    push_rect(&mut self.verts, x0, y0, cell_w, ch, rgba4_f(c));
                }

                if cell.c != ' ' && cell.c != '\0' {
                    let key = GlyphKey {
                        ch: cell.c,
                        bold: cell.flags.contains(Flags::BOLD),
                        italic: cell.flags.contains(Flags::ITALIC),
                        wide,
                    };
                    if let Some(entry) = self.ensure_glyph(key, fonts) {
                        if entry.width > 0 && entry.height > 0 {
                            let gx = x0 + entry.left as f32;
                            let gy = y0 + entry.top as f32;
                            let mode = if entry.is_color { 2.0 } else { 1.0 };
                            let col = if entry.is_color {
                                [1.0, 1.0, 1.0, 1.0]
                            } else {
                                rgba_f(fg_rgb, 255)
                            };
                            push_textured_rect(
                                &mut self.verts,
                                gx,
                                gy,
                                entry.width as f32,
                                entry.height as f32,
                                entry.u0,
                                entry.v0,
                                entry.u1,
                                entry.v1,
                                col,
                                mode,
                            );
                        }
                    }
                }

                // Underlines & strikethrough
                let hovered = overlays
                    .hovered_link
                    .is_some_and(|h| h.row == row_idx && col_idx >= h.start_col && col_idx <= h.end_col);
                let ul_rgb = if hovered {
                    palette.link_color
                } else {
                    cell.underline_color()
                        .map(|c| palette.resolve_color(c, term_colors, false))
                        .unwrap_or(fg_rgb)
                };
                let uy = y0 + metrics.underline_y as f32;
                let thick = metrics.stroke_thickness as f32;
                if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                    push_rect(&mut self.verts, x0, uy - 1.0, cell_w, 1.0, rgba_f(ul_rgb, 255));
                    push_rect(&mut self.verts, x0, uy + 1.0, cell_w, 1.0, rgba_f(ul_rgb, 255));
                } else if cell.flags.intersects(Flags::ALL_UNDERLINES) || hovered {
                    push_rect(&mut self.verts, x0, uy, cell_w, thick, rgba_f(ul_rgb, 255));
                }
                if cell.flags.contains(Flags::STRIKEOUT) {
                    let sy = y0 + metrics.strikeout_y as f32;
                    push_rect(&mut self.verts, x0, sy, cell_w, thick, rgba_f(fg_rgb, 255));
                }
            }
        }

        // Animated 4-corner spring cursor & trail quad.
        if overlays.cursor.visible && overlays.cursor.alpha > 0.01 {
            let cur_col = [
                palette.accent[0] as f32 / 255.0,
                palette.accent[1] as f32 / 255.0,
                palette.accent[2] as f32 / 255.0,
                overlays.cursor.alpha.clamp(0.0, 1.0),
            ];
            if overlays.cursor.shape == CursorShape::HollowBlock {
                let [rx, ry, rw, rh] = overlays.cursor.target_rect;
                let x = vp_x + rx;
                let y = vp_y + ry;
                let t = 2.0f32;
                push_rect(&mut self.verts, x, y, rw, t, cur_col);
                push_rect(&mut self.verts, x, y + rh - t, rw, t, cur_col);
                push_rect(&mut self.verts, x, y + t, t, (rh - 2.0 * t).max(0.0), cur_col);
                push_rect(&mut self.verts, x + rw - t, y + t, t, (rh - 2.0 * t).max(0.0), cur_col);
            } else {
                let c = overlays.cursor.corners;
                let pts = [
                    (vp_x + c[0].x, vp_y + c[0].y),
                    (vp_x + c[1].x, vp_y + c[1].y),
                    (vp_x + c[2].x, vp_y + c[2].y),
                    (vp_x + c[3].x, vp_y + c[3].y),
                ];
                push_quad(&mut self.verts, pts, cur_col);

                // Re-draw inverted glyph beneath block cursor.
                if overlays.cursor.shape == CursorShape::Block && overlays.cursor.alpha > 0.35 {
                    let cur_pt = term.grid().cursor.point;
                    let vp_row_i = cur_pt.line.0 + display_offset as i32;
                    if vp_row_i >= 0 && (vp_row_i as usize) < grid_rows {
                        let cell = &term.grid()[cur_pt.line][cur_pt.column];
                        if cell.c != ' '
                            && cell.c != '\0'
                            && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                        {
                            let wide = cell.flags.contains(Flags::WIDE_CHAR);
                            let key = GlyphKey {
                                ch: cell.c,
                                bold: cell.flags.contains(Flags::BOLD),
                                italic: cell.flags.contains(Flags::ITALIC),
                                wide,
                            };
                            if let Some(entry) = self.ensure_glyph(key, fonts) {
                                if entry.width > 0 && entry.height > 0 {
                                    let gx = vp_x + pad + (cur_pt.column.0 as f32) * cw + entry.left as f32;
                                    let gy = vp_y + pad + (vp_row_i as f32) * ch + overlays.scroll_px_offset + entry.top as f32;
                                    let inv = rgba_f(palette.cursor_text_color(), 255);
                                    push_textured_rect(
                                        &mut self.verts,
                                        gx,
                                        gy,
                                        entry.width as f32,
                                        entry.height as f32,
                                        entry.u0,
                                        entry.v0,
                                        entry.u1,
                                        entry.v1,
                                        inv,
                                        if entry.is_color { 2.0 } else { 1.0 },
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // Single batched draw call scissored to the terminal viewport.
        let vert_count = (self.verts.len() / FLOATS_PER_VERTEX) as GLsizei;
        if vert_count > 0 {
            let sc_x = vp_x.floor().max(0.0) as GLint;
            let sc_w = vp_w.ceil().max(0.0) as GLsizei;
            let sc_h = vp_h.ceil().max(0.0) as GLsizei;
            // OpenGL scissor origin is bottom-left.
            let sc_y = (win_h as GLint - (vp_y.floor() as GLint + sc_h)).max(0);
            let stride = (FLOATS_PER_VERTEX * std::mem::size_of::<f32>()) as GLsizei;

            // SAFETY: Active GL context; VBO, shader, and atlas texture are valid.
            unsafe {
                (self.gl.glViewport)(0, 0, win_w as GLsizei, win_h as GLsizei);
                (self.gl.glEnable)(GL_SCISSOR_TEST);
                (self.gl.glScissor)(sc_x, sc_y, sc_w, sc_h);
                (self.gl.glEnable)(GL_BLEND);
                // Premultiplied Porter-Duff source-over matching Wayland EGL / FemtoVG.
                (self.gl.glBlendFuncSeparate)(
                    GL_ONE,
                    GL_ONE_MINUS_SRC_ALPHA,
                    GL_ONE,
                    GL_ONE_MINUS_SRC_ALPHA,
                );

                (self.gl.glUseProgram)(self.program);
                (self.gl.glUniform2f)(self.loc_viewport, win_w as f32, win_h as f32);
                (self.gl.glUniform1i)(self.loc_atlas, 0);
                (self.gl.glUniform1f)(self.loc_bottom_radius, bottom_radius_px.max(0.0));

                if let Some(bind_vao) = self.gl.glBindVertexArray {
                    bind_vao(self.vao);
                }
                (self.gl.glBindBuffer)(GL_ARRAY_BUFFER, self.vbo);
                (self.gl.glBufferData)(
                    GL_ARRAY_BUFFER,
                    (self.verts.len() * std::mem::size_of::<f32>()) as GLsizeiptr,
                    self.verts.as_ptr() as *const c_void,
                    GL_STREAM_DRAW,
                );

                (self.gl.glEnableVertexAttribArray)(self.loc_pos);
                (self.gl.glVertexAttribPointer)(self.loc_pos, 2, GL_FLOAT, 0, stride, std::ptr::null());
                (self.gl.glEnableVertexAttribArray)(self.loc_uv);
                (self.gl.glVertexAttribPointer)(
                    self.loc_uv,
                    2,
                    GL_FLOAT,
                    0,
                    stride,
                    (2 * std::mem::size_of::<f32>()) as *const c_void,
                );
                (self.gl.glEnableVertexAttribArray)(self.loc_color);
                (self.gl.glVertexAttribPointer)(
                    self.loc_color,
                    4,
                    GL_FLOAT,
                    0,
                    stride,
                    (4 * std::mem::size_of::<f32>()) as *const c_void,
                );
                (self.gl.glEnableVertexAttribArray)(self.loc_mode);
                (self.gl.glVertexAttribPointer)(
                    self.loc_mode,
                    1,
                    GL_FLOAT,
                    0,
                    stride,
                    (8 * std::mem::size_of::<f32>()) as *const c_void,
                );

                (self.gl.glDrawArrays)(GL_TRIANGLES, 0, vert_count);

                (self.gl.glDisableVertexAttribArray)(self.loc_pos);
                (self.gl.glDisableVertexAttribArray)(self.loc_uv);
                (self.gl.glDisableVertexAttribArray)(self.loc_color);
                (self.gl.glDisableVertexAttribArray)(self.loc_mode);
            }
        }

        // Restore GL state completely for FemtoVG.
        // SAFETY: Restoring previously queried GL state inside the same active context.
        unsafe {
            (self.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, prev_unpack);
            (self.gl.glBindTexture)(GL_TEXTURE_2D, prev_tex as GLuint);
            (self.gl.glActiveTexture)(prev_active_tex as GLenum);
            (self.gl.glBindBuffer)(GL_ARRAY_BUFFER, prev_vbo as GLuint);
            if let Some(bind_vao) = self.gl.glBindVertexArray {
                bind_vao(prev_vao as GLuint);
            }
            (self.gl.glUseProgram)(prev_program as GLuint);
            (self.gl.glViewport)(prev_viewport[0], prev_viewport[1], prev_viewport[2], prev_viewport[3]);
            (self.gl.glScissor)(prev_scissor[0], prev_scissor[1], prev_scissor[2], prev_scissor[3]);
            (self.gl.glBlendFuncSeparate)(
                prev_blend_src_rgb as GLenum,
                prev_blend_dst_rgb as GLenum,
                prev_blend_src_alpha as GLenum,
                prev_blend_dst_alpha as GLenum,
            );
            if !prev_scissor_on {
                (self.gl.glDisable)(GL_SCISSOR_TEST);
            }
            if !prev_blend {
                (self.gl.glDisable)(GL_BLEND);
            }
        }
    }

    fn reset_atlas(&mut self) {
        self.glyphs.clear();
        self.atlas_x = 1;
        self.atlas_y = 1;
        self.shelf_h = 0;
    }

    fn ensure_glyph(&mut self, key: GlyphKey, fonts: &mut FontEngine) -> Option<AtlasEntry> {
        if let Some(&entry) = self.glyphs.get(&key) {
            return Some(entry);
        }
        let raster = fonts.rasterize(key).clone();
        if raster.width == 0 || raster.height == 0 {
            let empty = AtlasEntry {
                u0: 0.0,
                v0: 0.0,
                u1: 0.0,
                v1: 0.0,
                left: 0,
                top: 0,
                width: 0,
                height: 0,
                is_color: false,
            };
            self.glyphs.insert(key, empty);
            return Some(empty);
        }

        if raster.width + 2 > ATLAS_SIZE || raster.height + 2 > ATLAS_SIZE {
            return None;
        }
        if self.atlas_x + raster.width + 1 >= ATLAS_SIZE {
            self.atlas_x = 1;
            self.atlas_y += self.shelf_h + 1;
            self.shelf_h = 0;
        }
        if self.atlas_y + raster.height + 1 >= ATLAS_SIZE {
            self.reset_atlas();
        }

        let ax = self.atlas_x;
        let ay = self.atlas_y;
        self.atlas_x += raster.width + 1;
        self.shelf_h = self.shelf_h.max(raster.height);

        let rgba: Vec<u8> = if raster.is_color {
            raster.data
        } else {
            let mut out = Vec::with_capacity(raster.data.len() * 4);
            for a in raster.data {
                out.extend_from_slice(&[255, 255, 255, a]);
            }
            out
        };

        // SAFETY: `atlas_tex` is bound on GL_TEXTURE_2D with GL_UNPACK_ALIGNMENT = 1.
        unsafe {
            (self.gl.glTexSubImage2D)(
                GL_TEXTURE_2D,
                0,
                ax as GLint,
                ay as GLint,
                raster.width as GLsizei,
                raster.height as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                rgba.as_ptr() as *const c_void,
            );
        }

        let inv = 1.0 / ATLAS_SIZE as f32;
        let entry = AtlasEntry {
            u0: ax as f32 * inv,
            v0: ay as f32 * inv,
            u1: (ax + raster.width) as f32 * inv,
            v1: (ay + raster.height) as f32 * inv,
            left: raster.left,
            top: raster.top,
            width: raster.width,
            height: raster.height,
            is_color: raster.is_color,
        };
        self.glyphs.insert(key, entry);
        Some(entry)
    }
}

fn compile_shader(gl: &GlFns, ty: GLenum, src: &str) -> Option<GLuint> {
    let cstr = CString::new(src).ok()?;
    let ptr = cstr.as_ptr();
    // SAFETY: Active GL context, `ptr` is valid for the duration of `glShaderSource`.
    unsafe {
        let s = (gl.glCreateShader)(ty);
        (gl.glShaderSource)(s, 1, &ptr, std::ptr::null());
        (gl.glCompileShader)(s);
        let mut ok = 0;
        (gl.glGetShaderiv)(s, GL_COMPILE_STATUS, &mut ok);
        if ok == 0 {
            (gl.glDeleteShader)(s);
            return None;
        }
        Some(s)
    }
}

fn attrib_loc(gl: &GlFns, program: GLuint, name: &str) -> Option<GLuint> {
    let c = CString::new(name).ok()?;
    // SAFETY: Valid linked program in active GL context.
    let loc = unsafe { (gl.glGetAttribLocation)(program, c.as_ptr()) };
    (loc >= 0).then_some(loc as GLuint)
}

fn uniform_loc(gl: &GlFns, program: GLuint, name: &str) -> Option<GLint> {
    let c = CString::new(name).ok()?;
    // SAFETY: Valid linked program in active GL context.
    let loc = unsafe { (gl.glGetUniformLocation)(program, c.as_ptr()) };
    (loc >= 0).then_some(loc)
}

fn rgba_f(rgb: [u8; 3], a: u8) -> [f32; 4] {
    [
        rgb[0] as f32 / 255.0,
        rgb[1] as f32 / 255.0,
        rgb[2] as f32 / 255.0,
        a as f32 / 255.0,
    ]
}

fn rgba4_f(rgba: [u8; 4]) -> [f32; 4] {
    [
        rgba[0] as f32 / 255.0,
        rgba[1] as f32 / 255.0,
        rgba[2] as f32 / 255.0,
        rgba[3] as f32 / 255.0,
    ]
}

#[inline]
fn push_vert(v: &mut Vec<f32>, x: f32, y: f32, u: f32, uv_y: f32, c: [f32; 4], mode: f32) {
    v.extend_from_slice(&[x, y, u, uv_y, c[0], c[1], c[2], c[3], mode]);
}

fn push_rect(v: &mut Vec<f32>, x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) {
    let x1 = x + w;
    let y1 = y + h;
    push_vert(v, x, y, 0.0, 0.0, c, 0.0);
    push_vert(v, x1, y, 0.0, 0.0, c, 0.0);
    push_vert(v, x1, y1, 0.0, 0.0, c, 0.0);
    push_vert(v, x, y, 0.0, 0.0, c, 0.0);
    push_vert(v, x1, y1, 0.0, 0.0, c, 0.0);
    push_vert(v, x, y1, 0.0, 0.0, c, 0.0);
}

fn push_quad(v: &mut Vec<f32>, pts: [(f32, f32); 4], c: [f32; 4]) {
    push_vert(v, pts[0].0, pts[0].1, 0.0, 0.0, c, 0.0);
    push_vert(v, pts[1].0, pts[1].1, 0.0, 0.0, c, 0.0);
    push_vert(v, pts[2].0, pts[2].1, 0.0, 0.0, c, 0.0);
    push_vert(v, pts[0].0, pts[0].1, 0.0, 0.0, c, 0.0);
    push_vert(v, pts[2].0, pts[2].1, 0.0, 0.0, c, 0.0);
    push_vert(v, pts[3].0, pts[3].1, 0.0, 0.0, c, 0.0);
}

#[allow(clippy::too_many_arguments)]
fn push_textured_rect(
    v: &mut Vec<f32>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    c: [f32; 4],
    mode: f32,
) {
    let x1 = x + w;
    let y1 = y + h;
    push_vert(v, x, y, u0, v0, c, mode);
    push_vert(v, x1, y, u1, v0, c, mode);
    push_vert(v, x1, y1, u1, v1, c, mode);
    push_vert(v, x, y, u0, v0, c, mode);
    push_vert(v, x1, y1, u1, v1, c, mode);
    push_vert(v, x, y1, u0, v1, c, mode);
}
