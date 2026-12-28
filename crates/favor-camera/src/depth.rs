//! Portraits: what is behind a person goes out of focus as behind a fast lens. Bright points
//! become discs, and nothing of the person leaks into what is behind.

use crate::gl::{Gl, Program, Store, Texture, V};
use crate::mind::Small;

const HEAD: &str = "#version 300 es
precision highp float; precision highp int; precision highp sampler2D;
out vec4 o;
";

/// A smaller copy.
const COPY: &str = "
uniform sampler2D src; uniform vec2 size;
void main() {
    vec2 k = vec2(textureSize(src, 0)) / size;
    o = vec4(textureLod(src, gl_FragCoord.xy / size, max(log2(max(k.x, k.y)), 0.0)).rgb, 1.0);
}";

/// How much of a pixel is the person. The mask is coarse: of its nearest points those count that
/// have the colour of this pixel, so the edge follows the edge of the picture.
const EDGE: &str = "
uniform sampler2D mask; uniform int exact;
float person(vec2 uv, vec3 c) {
    if (exact == 0) return smoothstep(0.08, 0.92, texture(mask, uv).a);
    vec2 n = vec2(textureSize(mask, 0)), p = uv * n - 0.5; ivec2 b = ivec2(floor(p)), last = ivec2(n) - 1;
    float s = 0.0, w = 1e-5;
    for (int y = -1; y <= 2; y++) for (int x = -1; x <= 2; x++) {
        ivec2 q = b + ivec2(x, y); vec4 t = texelFetch(mask, clamp(q, ivec2(0), last), 0);
        vec2 d = vec2(q) - p; vec3 e = t.rgb - c;
        float k = exp(-dot(d, d) * 0.7 - dot(e, e) * 90.0) + 1e-5 * exp(-dot(d, d));
        s += t.a * k; w += k;
    }
    return smoothstep(0.06, 0.94, s / w);
}
";

/// Only what is behind, as light; lamps are brighter than a screen can show.
const BACK: &str = "
uniform sampler2D src; uniform vec2 size;
void main() {
    vec2 uv = gl_FragCoord.xy / size, k = vec2(textureSize(src, 0)) / size;
    float lod = max(log2(max(k.x, k.y)), 0.0);
    vec3 c = textureLod(src, uv, lod).rgb;
    float a = 1.0 - person(uv, c); a *= a;
    vec3 l = pow(c, vec3(2.2));
    // A lamp is a small bright place in a darker one; a white wall is only white.
    const vec3 Y = vec3(0.3, 0.6, 0.1);
    float lone = dot(c, Y) - dot(textureLod(src, uv, lod + 5.0).rgb, Y);
    l *= 1.0 + 6.0 * smoothstep(0.86, 1.0, max(max(c.r, c.g), c.b)) * smoothstep(0.25, 0.6, lone);
    o = vec4(l * a, a);
}";

/// The disc of the lens: points on a spiral, as many to each part of it.
const DISC: &str = "
uniform sampler2D src; uniform float radius;
void main() {
    vec2 one = 1.0 / vec2(textureSize(src, 0)), uv = gl_FragCoord.xy * one;
    vec4 s = texture(src, uv) * 0.5;
    // Turned a little from pixel to pixel: rings become fine grain, which the next step takes.
    float turn = fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) * 6.2831853;
    const int N = 96;
    for (int i = 0; i < N; i++) {
        float r = sqrt((float(i) + 0.5) / float(N)) * radius, f = float(i) * 2.3999632 + turn;
        s += texture(src, uv + vec2(cos(f), sin(f)) * r * one);
    }
    o = s / (float(N) + 0.5);
}";

const FILL: &str = "
uniform sampler2D src;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), last = textureSize(src, 0) - 1;
    vec4 s = vec4(0.0);
    for (int y = -2; y <= 2; y++) for (int x = -2; x <= 2; x++) s += texelFetch(src, clamp(p + ivec2(x, y), ivec2(0), last), 0);
    o = s / 25.0;
}";

const JOIN: &str = "
uniform sampler2D src, back; uniform vec2 size;
void main() {
    vec2 uv = gl_FragCoord.xy / size;
    vec3 c = texelFetch(src, ivec2(gl_FragCoord.xy), 0).rgb;
    vec4 b = texture(back, uv);
    float a = person(uv, c);
    // Where nothing is behind for a whole disc around, the picture stays.
    vec3 far = mix(pow(c, vec3(2.2)), b.rgb / max(b.a, 1e-4), smoothstep(0.0, 0.02, b.a));
    vec3 v = pow(clamp(far, 0.0, 1.0), vec3(1.0 / 2.2));
    // A trace of grain: smooth walls would show steps.
    v += (fract(52.9829189 * fract(dot(gl_FragCoord.xy, vec2(0.06711056, 0.00583715)))) - 0.5) / 160.0;
    o = vec4(mix(v, c, a), 1.0);
}";

pub struct Depth {
    copy: Program,
    back: Program,
    disc: Program,
    fill: Program,
    join: Program,
    /// The mask as it came last.
    mask: Option<Texture>,
    /// Room for what is behind.
    room: Option<[Texture; 2]>,
}

impl Depth {
    pub fn new(gl: &Gl) -> Result<Self, String> {
        Ok(Self {
            copy: gl.program(&format!("{HEAD}{COPY}"))?,
            back: gl.program(&format!("{HEAD}{EDGE}{BACK}"))?,
            disc: gl.program(&format!("{HEAD}{DISC}"))?,
            fill: gl.program(&format!("{HEAD}{FILL}"))?,
            join: gl.program(&format!("{HEAD}{EDGE}{JOIN}"))?,
            mask: None,
            room: None,
        })
    }

    /// A small copy of a finished picture; its smaller copies must be drawn.
    pub fn small(&self, gl: &Gl, from: &Texture, w: u32, h: u32) -> Result<Small, String> {
        let t = gl.texture(w, h, Store::Rgba8, None)?;
        gl.draw(&self.copy, &t, &[("src", from)], &[("size", V::F2([w as f32, h as f32]))]);
        let px = gl.read(&t, 0, 0, w, h);
        gl.free(t);
        Ok(Small { px, w, h })
    }

    /// What `mind` found, for the pictures that follow.
    pub fn person(&mut self, gl: &Gl, s: Option<&Small>) -> Result<(), String> {
        let Some(s) = s else {
            if let Some(t) = self.mask.take() {
                gl.free(t);
            }
            return Ok(());
        };
        if self.mask.as_ref().is_none_or(|t| (t.w, t.h) != (s.w, s.h)) {
            if let Some(t) = self.mask.replace(gl.texture(s.w, s.h, Store::Rgba8, None)?) {
                gl.free(t);
            }
        }
        gl.put(self.mask.as_ref().unwrap(), &s.px);
        Ok(())
    }

    pub fn has_person(&self) -> bool {
        self.mask.is_some()
    }

    /// Draws `from` into `to` of the same size, blurred behind the person. `amount` is 0..1;
    /// `exact` looks for the edge of every hair and is for photos. `from` has smaller copies.
    pub fn draw(&mut self, gl: &Gl, from: &Texture, to: &Texture, amount: f32, exact: bool) -> Result<(), String> {
        let Some(mask) = &self.mask else { return Err("no person".into()) };
        let long = if exact { 1280.0 } else { 560.0f32 };
        let k = (long / from.w.max(from.h) as f32).min(1.0);
        let (w, h) = (((from.w as f32 * k) as u32).max(1), ((from.h as f32 * k) as u32).max(1));
        if self.room.as_ref().is_none_or(|r| (r[0].w, r[0].h) != (w, h)) {
            for t in self.room.take().into_iter().flatten() {
                gl.free(t);
            }
            self.room = Some([gl.texture(w, h, Store::Half, None)?, gl.texture(w, h, Store::Half, None)?]);
        }
        let [a, b] = self.room.as_ref().unwrap();
        let size = |t: &Texture| ("size", V::F2([t.w as f32, t.h as f32]));
        let e = || ("exact", V::I(exact as i32));
        gl.draw(&self.back, a, &[("src", from), ("mask", mask)], &[size(a), e()]);
        let radius = w.min(h) as f32 * (0.004 + 0.036 * amount.clamp(0.0, 1.0));
        gl.draw(&self.disc, b, &[("src", a)], &[("radius", V::F(radius))]);
        gl.draw(&self.fill, a, &[("src", b)], &[]);
        gl.draw(&self.join, to, &[("src", from), ("back", a), ("mask", mask)], &[size(to), e()]);
        Ok(())
    }

    pub fn free(&mut self, gl: &Gl) {
        for t in self.room.take().into_iter().flatten().chain(self.mask.take()) {
            gl.free(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stripes behind, a red person in the middle, whose mask is eight times coarser.
    #[test]
    fn what_is_behind_is_soft_and_the_person_is_not() {
        let Ok(gl) = Gl::new(None) else { return };
        let (w, h) = (512u32, 384u32);
        let inside = |x: u32, y: u32| (x as i32 - 256).pow(2) + (y as i32 - 192).pow(2) < 100 * 100;
        let px: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                if inside(x, y) { if y / 4 % 2 == 0 { [200, 40, 40, 255] } else { [160, 30, 30, 255] } } else if x / 8 % 2 == 0 { [40, 60, 40, 255] } else { [120, 200, 130, 255] }
            })
            .collect();
        let from = gl.deep(w, h, Store::Rgba8).unwrap();
        gl.put(&from, &px);
        gl.copies(&from);
        let mut d = Depth::new(&gl).unwrap();
        let mut s = d.small(&gl, &from, 64, 48).unwrap();
        s.px.chunks_exact_mut(4).enumerate().for_each(|(i, p)| p[3] = if inside((i as u32 % 64) * 8 + 4, (i as u32 / 64) * 8 + 4) { 255 } else { 0 });
        d.person(&gl, Some(&s)).unwrap();
        let to = gl.texture(w, h, Store::Rgba8, None).unwrap();
        for exact in [false, true] {
            d.draw(&gl, &from, &to, 1.0, exact).unwrap();
            let out = gl.read(&to, 0, 0, w, h);
            let at = |x: u32, y: u32| { let i = ((y * w + x) * 4) as usize; [out[i] as i32, out[i + 1] as i32, out[i + 2] as i32] };
            assert_eq!(at(256, 192), [200, 40, 40], "the person is untouched");
            assert_eq!(at(256, 196), [160, 30, 30]);
            let row: Vec<i32> = (20..100).map(|x| at(x, 60)[1]).collect();
            let (low, high) = (row.iter().min().unwrap(), row.iter().max().unwrap());
            assert!(high - low < 25 && *low > 90, "stripes of 60 and 200 become one: {low}..{high}");
            // Beside the person there is no red glow.
            let c = at(256 - 112, 192);
            assert!(c[1] > c[0] + 25, "{c:?}");
        }
    }
}
