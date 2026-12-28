//! Cheap live wallpaper frames at full sharpness.
//!
//! Shading every pixel of a live wallpaper takes an integrated GPU 3–6 ms per 1080p frame (a refresh
//! of a 165 Hz monitor is 6 ms), so everything else on screen misses its frame. Yet
//! nearly all of the picture is smooth light; thin lines, edges and stars cover a few percent.
//! Each frame therefore goes in three passes:
//!
//! 1. *sparse*: one pixel of every `BLOCK`×`BLOCK` block, shaded exactly as in the full picture
//!    (a different pixel each frame) but for wider hairlines, so that none is missed;
//! 2. *detail*: where a sparse pixel stands out from its neighbours there is something fine.
//!    A found spot stays marked for a few frames;
//! 3. the picture: the sparse picture stretched, with the usual per-pixel grain on top, and the
//!    marked spots shaded in full. The first of these also fills a stencil, so the GPU skips the
//!    costly shader everywhere else without starting it.
//!
//! Before that, what depends only on the column (the course of every wave, ridge and fold) is
//! worked out once per column into a small texture instead of once per pixel.
//!
//! No earlier colours are reused, so nothing can smear or trail.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::{
    ffi, GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::{Bind, Color32F, Frame, Offscreen, Renderer, Texture};
use std::time::{Duration, Instant};

use smithay::utils::{Buffer, Physical, Rectangle, Size, Transform};

/// Side of the pixel block of which the sparse pass shades one pixel.
pub const BLOCK: i32 = 4;

/// All pixels of a block are looked at in this many frames.
const ROUND: usize = (BLOCK * BLOCK) as usize;

/// Frames a spot stays marked after something fine was last seen in it.
const HOLD: usize = 8;

/// Rows of the per-column texture (`LINE_ROWS` in common.glsl).
const LINE_ROWS: i32 = 24;

/// Uniforms of the passes' own programs, beside the wallpaper's. The plain full-frame program has
/// none of them, so nothing set here can leak into other draws.
fn uniform_names() -> [UniformName<'static>; 5] {
    [
        UniformName::new("u_pass", UniformType::_1f),
        UniformName::new("u_lines", UniformType::_1i),
        UniformName::new("u_sparse", UniformType::_1i),
        UniformName::new("u_detail", UniformType::_1i),
        UniformName::new("u_sparse_uv", UniformType::_4f),
    ]
}

/// Pixel of the block shaded in frame `i`. Any `BLOCK` frames in a row from a multiple of it look
/// at every column and every row once, so that a thin upright or level line cannot slip by.
fn block_pixel(i: usize) -> (i32, i32) {
    const ORDER: [i32; BLOCK as usize] = [0, 2, 1, 3];
    let (step, round) = (i % ORDER.len(), i / ORDER.len() % ORDER.len());
    (ORDER[step], (ORDER[step] + ORDER[round]) % BLOCK)
}

const DETAIL: &str = r#"#version 100
//_DEFINES_
precision highp float;
uniform sampler2D tex;
uniform sampler2D u_before;
uniform float alpha;
varying vec2 v_coords;
uniform vec2 u_texel;
uniform float u_fade;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
void main() {
    vec3 c = texture2D(tex, v_coords).rgb;
    vec3 l = texture2D(tex, v_coords - vec2(u_texel.x, 0.0)).rgb;
    vec3 r = texture2D(tex, v_coords + vec2(u_texel.x, 0.0)).rgb;
    vec3 t = texture2D(tex, v_coords - vec2(0.0, u_texel.y)).rgb;
    vec3 b = texture2D(tex, v_coords + vec2(0.0, u_texel.y)).rgb;
    vec3 d = max(abs(c - 0.5 * (l + r)), abs(c - 0.5 * (t + b)));
    float found = step(THRESHOLD, max(d.r, max(d.g, d.b)));
    gl_FragColor = vec4(max(found, texture2D(u_before, v_coords).r - u_fade), 0.0, 0.0, 1.0);
}
"#;

/// How far (of 1.0) a sparse pixel must be off the line between its neighbours to count.
const THRESHOLD: f32 = 3.0 / 255.0;

/// How a frame is drawn. Which one is the cheapest depends on the graphics chip: one that draws in
/// tiles pays more for the passes and the stencil than it saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// The three passes with a stencil.
    Stencil,
    /// The sparse picture and the detail, then all in one pass.
    Spots,
    /// Every pixel in full; only what a column has in common is worked out before.
    Lines,
    /// The wallpaper's own program and nothing else.
    Plain,
}

impl Way {
    pub const ALL: [Way; 4] = [Way::Stencil, Way::Spots, Way::Lines, Way::Plain];
}

/// Rounds in which every way draws some frames before the cheapest is taken. The first only wakes
/// the GPU and does not count, nor does the first frame of a way: it starts without what the frame
/// before could have left to it.
const ROUNDS: usize = 3;
const IN_ROW: usize = 4;
const TRIAL: usize = ROUNDS * IN_ROW * Way::ALL.len();

/// What each way has cost so far.
#[derive(Debug, Clone, Copy)]
struct Trial {
    cost: [Duration; Way::ALL.len()],
    drawn: usize,
}

impl Trial {
    const NEW: Self = Self { cost: [Duration::MAX; Way::ALL.len()], drawn: 0 };

    /// The way of the next frame, and whether its cost is still of interest.
    fn next(&self) -> (Way, bool) {
        if self.drawn < TRIAL {
            return (Way::ALL[self.drawn / IN_ROW % Way::ALL.len()], true);
        }
        let best = (0..Way::ALL.len()).min_by_key(|&i| self.cost[i]).unwrap_or(0);
        (Way::ALL[best], false)
    }

    fn took(&mut self, time: Duration) {
        let i = self.drawn / IN_ROW % Way::ALL.len();
        if self.drawn >= IN_ROW * Way::ALL.len() && self.drawn % IN_ROW > 0 {
            self.cost[i] = self.cost[i].min(time);
        }
        self.drawn += 1;
    }
}

/// One wallpaper's programs for the passes, compiled for one GL context.
#[derive(Debug, Clone)]
pub struct AdaptivePrograms {
    lines: GlesPixelProgram,
    /// The wallpaper itself, for the sparse pass and the spots with detail.
    parts: GlesPixelProgram,
    detail: GlesTexProgram,
    smooth: GlesPixelProgram,
    spots: GlesPixelProgram,
}

impl AdaptivePrograms {
    /// `names`: the wallpaper's own uniforms.
    pub fn compile(gles: &mut GlesRenderer, kind: crate::Kind, names: &[UniformName<'_>]) -> Result<Self, GlesError> {
        let names: Vec<_> = names.iter().cloned().chain(uniform_names()).collect();
        Ok(Self {
            lines: gles.compile_custom_pixel_shader(kind.lines_shader(), &names)?,
            parts: gles.compile_custom_pixel_shader(kind.parts_shader(), &names)?,
            detail: gles.compile_custom_texture_shader(
                DETAIL.replace("THRESHOLD", &format!("{THRESHOLD:.6}")),
                &[
                    UniformName::new("u_before", UniformType::_1i),
                    UniformName::new("u_texel", UniformType::_2f),
                    UniformName::new("u_fade", UniformType::_1f),
                ],
            )?,
            smooth: gles.compile_custom_pixel_shader(kind.smooth_shader(), &names)?,
            spots: gles.compile_custom_pixel_shader(kind.spots_shader(), &names)?,
        })
    }
}

/// The small textures of one output.
#[derive(Debug)]
pub struct AdaptiveShading {
    size: Size<i32, Physical>,
    small: Size<i32, Physical>,
    lines: GlesTexture,
    sparse: GlesTexture,
    detail: [GlesTexture; 2],
    /// Depth-stencil texture of the full size: 1 where the smooth pass has drawn.
    stencil: GlesTexture,
    current: usize,
    frame: usize,
    started: bool,
    trial: Trial,
}

impl AdaptiveShading {
    pub fn new(gles: &mut GlesRenderer, size: Size<i32, Physical>) -> Result<Self, GlesError> {
        let small = Size::<i32, Physical>::from(((size.w + BLOCK - 1) / BLOCK, (size.h + BLOCK - 1) / BLOCK));
        let buf = Size::<i32, Buffer>::from((small.w, small.h));
        // Half floats: positions in the first, stretched gradients without bands in the second.
        // A GPU without them keeps plain full frames.
        let lines = gles.create_buffer(Fourcc::Abgr16161616f, Size::from((size.w, LINE_ROWS)))?;
        let sparse = gles.create_buffer(Fourcc::Abgr16161616f, buf)?;
        let detail = [gles.create_buffer(Fourcc::Abgr8888, buf)?, gles.create_buffer(Fourcc::Abgr8888, buf)?];
        let stencil = stencil_texture(gles, size)?;
        Ok(Self { size, small, lines, sparse, detail, stencil, current: 0, frame: 0, started: false, trial: Trial::NEW })
    }

    /// Size of the picture these textures are for.
    pub fn size(&self) -> Size<i32, Physical> {
        self.size
    }

    /// Forgets where the detail was: the next frame has little in common with the last one.
    pub fn restart(&mut self) {
        self.started = false;
    }

    /// Another wallpaper: which way is the cheapest has to be found out again.
    pub fn choose_again(&mut self) {
        self.started = false;
        self.trial = Trial::NEW;
    }

    /// The ways are still being compared: the clock of the GPU should not change meanwhile.
    pub fn is_comparing(&self) -> bool {
        self.trial.next().1
    }

    /// Renders the wallpaper with its `uniforms` into `target` (of [`Self::size`]) in the way that is
    /// the cheapest on this graphics chip; that way, when it has just been found out. `plain`: the
    /// wallpaper's own program.
    pub fn draw(
        &mut self,
        gles: &mut GlesRenderer,
        plain: &GlesPixelProgram,
        programs: &AdaptivePrograms,
        uniforms: &[Uniform<'static>],
        target: &mut GlesTexture,
    ) -> Result<Option<Way>, GlesError> {
        let (way, asked) = self.trial.next();
        if !asked {
            return self.render(gles, way, plain, programs, uniforms, target).map(|()| None);
        }
        // SAFETY: the context is current inside `with_context`.
        let finish = |gles: &mut GlesRenderer| gles.with_context(|gl| unsafe { gl.Finish() });
        finish(gles)?;
        let start = Instant::now();
        self.render(gles, way, plain, programs, uniforms, target)?;
        finish(gles)?;
        self.trial.took(start.elapsed());
        let (best, still) = self.trial.next();
        Ok((!still).then_some(best))
    }

    /// Renders one frame in the given way.
    pub fn render(
        &mut self,
        gles: &mut GlesRenderer,
        way: Way,
        plain: &GlesPixelProgram,
        programs: &AdaptivePrograms,
        uniforms: &[Uniform<'static>],
        target: &mut GlesTexture,
    ) -> Result<(), GlesError> {
        self.frame = (self.frame + 1) % ROUND;
        let (px, py) = block_pixel(self.frame);
        let (small, block) = (self.small, f64::from(BLOCK));
        let full = Size::<i32, Buffer>::from((self.size.w, self.size.h));
        let with = |extra: &[Uniform<'static>]| -> Vec<Uniform<'static>> {
            uniforms.iter().chain(extra).cloned().collect()
        };

        if way == Way::Plain {
            self.started = false;
            let mut fb = gles.bind(target)?;
            let mut frame = gles.render(&mut fb, self.size, Transform::Normal)?;
            let rect = Rectangle::from_size(self.size);
            frame.render_pixel_shader_to(plain, Rectangle::from_size(full.to_f64()), rect, full, None, 1.0, uniforms)?;
            let _ = frame.finish()?;
            return Ok(());
        }

        {
            let rows = Size::<i32, Physical>::from((self.size.w, LINE_ROWS));
            let mut fb = gles.bind(&mut self.lines)?;
            let mut frame = gles.render(&mut fb, rows, Transform::Normal)?;
            blending(&mut frame, false)?;
            let drawn = frame.render_pixel_shader_to(
                &programs.lines,
                Rectangle::from_size(full.to_f64()),
                Rectangle::from_size(rows),
                // `size` is the picture's in every shader; the source rectangle spans it whole.
                full,
                None,
                1.0,
                uniforms,
            );
            blending(&mut frame, true)?;
            drawn?;
            let _ = frame.finish()?;
        }

        if way == Way::Lines {
            // What the other ways know of the detail grows old.
            self.started = false;
            let mut fb = gles.bind(target)?;
            let mut frame = gles.render(&mut fb, self.size, Transform::Normal)?;
            blending(&mut frame, false)?;
            bind_units(&mut frame, &[(3, Some(&self.lines), ffi::NEAREST)])?;
            let drawn = frame.render_pixel_shader_to(
                &programs.parts,
                Rectangle::from_size(full.to_f64()),
                Rectangle::from_size(self.size),
                full,
                None,
                1.0,
                &with(&[Uniform::new("u_pass", 2.0f32), Uniform::new("u_lines", 3i32)]),
            );
            bind_units(&mut frame, &[(3, None, 0)])?;
            blending(&mut frame, true)?;
            drawn?;
            let _ = frame.finish()?;
            return Ok(());
        }

        // 1. Fragment (i, j) must stand for the centre of pixel (i * BLOCK + px, j * BLOCK + py);
        // by itself it stands for the centre of its block.
        let shift = |p: i32| f64::from(p) + 0.5 - block * 0.5;
        {
            let mut fb = gles.bind(&mut self.sparse)?;
            let mut frame = gles.render(&mut fb, small, Transform::Normal)?;
            let rect = Rectangle::from_size(small);
            // Alpha carries the grain amount, so nothing may shine through.
            frame.clear(Color32F::TRANSPARENT, &[rect])?;
            bind_units(&mut frame, &[(3, Some(&self.lines), ffi::NEAREST)])?;
            let drawn = frame.render_pixel_shader_to(
                &programs.parts,
                Rectangle::new(
                    (shift(px), shift(py)).into(),
                    (f64::from(small.w) * block, f64::from(small.h) * block).into(),
                ),
                rect,
                full,
                None,
                1.0,
                &with(&[Uniform::new("u_pass", 1.0f32), Uniform::new("u_lines", 3i32)]),
            );
            bind_units(&mut frame, &[(3, None, 0)])?;
            drawn?;
            // No CPU wait here or below: the GPU keeps the passes in order by itself.
            let _ = frame.finish()?;
        }

        // 2. On the first frame nothing is known yet: everything counts as detail.
        let before = self.detail[self.current].clone();
        let next = 1 - self.current;
        {
            let mut fb = gles.bind(&mut self.detail[next])?;
            let mut frame = gles.render(&mut fb, small, Transform::Normal)?;
            let rect = Rectangle::from_size(small);
            if self.started {
                bind_units(&mut frame, &[(1, Some(&before), ffi::NEAREST)])?;
                let drawn = frame.render_texture_from_to(
                    &self.sparse,
                    Rectangle::from_size(self.sparse.size().to_f64()),
                    rect,
                    &[rect],
                    &[rect],
                    Transform::Normal,
                    1.0,
                    Some(&programs.detail),
                    &[
                        Uniform::new("u_before", 1i32),
                        Uniform::new("u_texel", [1.0 / small.w as f32, 1.0 / small.h as f32]),
                        Uniform::new("u_fade", 1.0 / HOLD as f32),
                    ],
                );
                bind_units(&mut frame, &[(1, None, 0)])?;
                drawn?;
            } else {
                frame.clear(Color32F::new(1.0, 0.0, 0.0, 1.0), &[rect])?;
            }
            let _ = frame.finish()?;
        }
        self.current = next;
        self.started = true;

        // 3. Pixel p of the picture lies at ((p - (px, py)) / BLOCK) in the sparse one.
        let detail = self.detail[next].clone();
        let grid = [(small.w * BLOCK) as f32, (small.h * BLOCK) as f32];
        let map = [
            full.w as f32 / grid[0],
            full.h as f32 / grid[1],
            -shift(px) as f32 / grid[0],
            -shift(py) as f32 / grid[1],
        ];
        let rect = Rectangle::from_size(self.size);
        let mut fb = gles.bind(target)?;
        let mut frame = gles.render(&mut fb, self.size, Transform::Normal)?;
        if way == Way::Spots {
            blending(&mut frame, false)?;
            let units = [(1, Some(&self.sparse), ffi::LINEAR), (2, Some(&detail), ffi::LINEAR), (3, Some(&self.lines), ffi::NEAREST)];
            bind_units(&mut frame, &units)?;
            let drawn = frame.render_pixel_shader_to(
                &programs.spots,
                Rectangle::from_size(full.to_f64()),
                rect,
                full,
                None,
                1.0,
                &with(&[
                    Uniform::new("u_pass", 2.0f32),
                    Uniform::new("u_lines", 3i32),
                    Uniform::new("u_sparse", 1i32),
                    Uniform::new("u_detail", 2i32),
                    Uniform::new("u_sparse_uv", map),
                ]),
            );
            bind_units(&mut frame, &[(1, None, 0), (2, None, 0), (3, None, 0)])?;
            blending(&mut frame, true)?;
            drawn?;
            let _ = frame.finish()?;
            return Ok(());
        }
        let stencil = self.stencil.tex_id();
        let usable = frame.with_context(|gl| {
            // SAFETY: the context is current and the target's framebuffer is bound; everything
            // set here is undone below.
            unsafe {
                gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::DEPTH_STENCIL_ATTACHMENT, ffi::TEXTURE_2D, stencil, 0);
                let ok = gl.CheckFramebufferStatus(ffi::FRAMEBUFFER) == ffi::FRAMEBUFFER_COMPLETE;
                if ok {
                    gl.ClearStencil(0);
                    gl.StencilMask(0xff);
                    gl.Clear(ffi::STENCIL_BUFFER_BIT);
                    gl.Enable(ffi::STENCIL_TEST);
                    gl.StencilFunc(ffi::ALWAYS, 1, 0xff);
                    gl.StencilOp(ffi::KEEP, ffi::KEEP, ffi::REPLACE);
                    gl.Disable(ffi::BLEND);
                }
                ok
            }
        })?;
        let mut drawn = Ok(());
        if usable {
            bind_units(&mut frame, &[(1, Some(&self.sparse), ffi::LINEAR), (2, Some(&detail), ffi::LINEAR)])?;
            drawn = frame.render_pixel_shader_to(
                &programs.smooth,
                Rectangle::from_size(full.to_f64()),
                rect,
                full,
                None,
                1.0,
                &with(&[
                    Uniform::new("u_sparse", 1i32),
                    Uniform::new("u_detail", 2i32),
                    Uniform::new("u_sparse_uv", map),
                ]),
            );
            bind_units(&mut frame, &[(1, None, 0), (2, None, 0)])?;
            frame.with_context(|gl| {
                // SAFETY: as above.
                unsafe {
                    gl.StencilFunc(ffi::EQUAL, 0, 0xff);
                    gl.StencilOp(ffi::KEEP, ffi::KEEP, ffi::KEEP);
                }
            })?;
        }
        // Without a stencil every pixel is shaded: dearer, never wrong.
        if drawn.is_ok() {
            bind_units(&mut frame, &[(3, Some(&self.lines), ffi::NEAREST)])?;
            drawn = frame.render_pixel_shader_to(
                &programs.parts,
                Rectangle::from_size(full.to_f64()),
                rect,
                full,
                None,
                1.0,
                &with(&[Uniform::new("u_pass", 2.0f32), Uniform::new("u_lines", 3i32)]),
            );
            bind_units(&mut frame, &[(3, None, 0)])?;
        }
        frame.with_context(|gl| {
            // SAFETY: as above.
            unsafe {
                gl.Disable(ffi::STENCIL_TEST);
                gl.FramebufferTexture2D(ffi::FRAMEBUFFER, ffi::DEPTH_STENCIL_ATTACHMENT, ffi::TEXTURE_2D, 0, 0);
                gl.Enable(ffi::BLEND);
            }
        })?;
        drawn?;
        let _ = frame.finish()?;
        Ok(())
    }
}

fn blending(frame: &mut GlesFrame<'_, '_>, on: bool) -> Result<(), GlesError> {
    // SAFETY: the context is current; Smithay keeps blending on and callers restore that.
    frame.with_context(|gl| unsafe {
        if on {
            gl.Enable(ffi::BLEND);
        } else {
            gl.Disable(ffi::BLEND);
        }
    })
}

fn stencil_texture(gles: &mut GlesRenderer, size: Size<i32, Physical>) -> Result<GlesTexture, GlesError> {
    let tex = gles.with_context(|gl| {
        let mut tex = 0;
        // SAFETY: the context is current; the binding is reset.
        unsafe {
            gl.GenTextures(1, &mut tex);
            gl.BindTexture(ffi::TEXTURE_2D, tex);
            gl.TexImage2D(
                ffi::TEXTURE_2D,
                0,
                ffi::DEPTH24_STENCIL8 as i32,
                size.w,
                size.h,
                0,
                ffi::DEPTH_STENCIL,
                ffi::UNSIGNED_INT_24_8,
                std::ptr::null(),
            );
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::NEAREST as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::NEAREST as i32);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
        }
        tex
    })?;
    // SAFETY: a fresh texture nobody else owns; Smithay deletes it with the last reference.
    Ok(unsafe {
        GlesTexture::from_raw(gles, Some(ffi::DEPTH24_STENCIL8), true, tex, Size::from((size.w, size.h)))
    })
}

/// Binds (or frees) texture units beside Smithay's own unit 0.
fn bind_units(frame: &mut GlesFrame<'_, '_>, units: &[(u32, Option<&GlesTexture>, u32)]) -> Result<(), GlesError> {
    frame.with_context(|gl| {
        for (unit, tex, filter) in units {
            // SAFETY: the context is current; Smithay only uses unit 0, which is made active again.
            unsafe {
                gl.ActiveTexture(ffi::TEXTURE0 + unit);
                gl.BindTexture(ffi::TEXTURE_2D, tex.map_or(0, |t| t.tex_id()));
                if tex.is_some() {
                    gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, *filter as i32);
                    gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, *filter as i32);
                    gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE as i32);
                    gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE as i32);
                }
                gl.ActiveTexture(ffi::TEXTURE0);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cheapest_way_is_taken() {
        let mut t = Trial::NEW;
        while let (way, true) = t.next() {
            // The first frame of all is a slow one, whichever way draws it.
            let ms = if t.drawn % IN_ROW == 0 { 90 } else { 9 - [3, 5, 2, 1][way as usize] };
            t.took(Duration::from_millis(ms));
        }
        assert_eq!((t.next().0, t.drawn), (Way::Spots, TRIAL));
        assert_eq!(t.cost[0], Duration::from_millis(6));
    }

    #[test]
    fn every_pixel_of_a_block_is_visited_once_per_round() {
        let mut seen: Vec<(i32, i32)> = (0..ROUND).map(block_pixel).collect();
        seen.sort();
        let all: Vec<(i32, i32)> = (0..BLOCK).flat_map(|x| (0..BLOCK).map(move |y| (x, y))).collect();
        assert_eq!(seen, all);
        for round in (0..ROUND).collect::<Vec<_>>().chunks(BLOCK as usize) {
            let mut rows: Vec<i32> = round.iter().map(|&i| block_pixel(i).1).collect();
            rows.sort();
            assert_eq!(rows, (0..BLOCK).collect::<Vec<_>>());
        }
    }
}
