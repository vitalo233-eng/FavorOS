// Shared header for FavorOS live-wallpaper pixel shaders (GLSL ES 1.00).
// Smithay provides: varying v_coords (0..1 across the region), uniform size (px), uniform alpha.
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform float u_time;    // seconds
uniform float u_phase;   // extra phase (unlock surge)
uniform float u_lock;    // 0 = desktop, 1 = lock screen
uniform float u_burst;   // 0..1 unlock shockwave, 0 = none
uniform float u_energy;  // 0..1 intensity
uniform float u_dark;    // 1 = dark theme, 0 = light
uniform float u_unlock;  // 0..1 asymmetric unlock "breath" impulse, 0 at rest/locking
uniform vec3 u_accent;   // normalized RGB accent colour (0..1)
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float sstep(float e0, float e1, float x) {
    float t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}
float smoother(float x) {
    x = clamp(x, 0.0, 1.0);
    return x * x * x * (x * (x * 6.0 - 15.0) + 10.0);
}
float hash12(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}
vec2 hash22(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.xx + p3.yz) * p3.zy);
}
float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    float a = hash12(i);
    float b = hash12(i + vec2(1.0, 0.0));
    float c = hash12(i + vec2(0.0, 1.0));
    float d = hash12(i + vec2(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
float fbm2(vec2 p) {
    float v = 0.65 * noise(p);
    p = vec2(0.8 * p.x - 0.6 * p.y, 0.6 * p.x + 0.8 * p.y) * 2.02 + vec2(17.3, 31.7);
    v += 0.35 * noise(p);
    return v;
}
// Hardware-native exponential falloff for x >= 0 (2 instructions on GCN/RDNA2 vs 6 for rational approx).
float fast_exp_neg(float x) {
    return exp(-max(x, 0.0));
}
// Rotate RGB around the neutral diagonal (1,1,1)/sqrt(3) to derive harmonious accent companions.
// Preserves luma and saturation (so Graphite stays sleek cool-silver without turning muddy).
vec3 hue_rot(vec3 c, float ca, float sa) {
    const vec3 k = vec3(0.57735027);
    return clamp(c * ca + cross(k, c) * sa + k * dot(k, c) * (1.0 - ca), 0.0, 1.0);
}
// Harmonious primary / +42 deg / -36 deg accent triad + deep dark / soft porcelain backdrops.
vec3 accent_hi() {
    return clamp(mix(u_accent, u_accent * 1.12 + vec3(0.04), 0.45), 0.0, 1.0);
}
vec3 accent_pos() {
    return hue_rot(accent_hi(), 0.7431, 0.6691); // +42 deg
}
vec3 accent_neg() {
    return hue_rot(accent_hi(), 0.8090, -0.5878); // -36 deg
}
vec3 accent_deep(vec3 base_dark, float strength) {
    return mix(base_dark, u_accent * 0.16 + vec3(0.012, 0.014, 0.028), strength);
}
vec3 accent_light_bg(vec3 base_light, float strength) {
    vec3 pastel = mix(vec3(0.95, 0.96, 0.99), u_accent, 0.18);
    return mix(base_light, pastel, strength);
}
vec3 accent_for_light(vec3 c) {
    // Slightly deeper/richer chroma so shapes stay crisp over light porcelain backgrounds.
    float luma = dot(c, vec3(0.299, 0.587, 0.114));
    vec3 sat = mix(vec3(luma), c, 1.15);
    return clamp(sat * 0.78, 0.0, 1.0);
}
// Physical-pixel step in normalized Y coordinates (exact 1:1 native sharpness at any scale/rotation).
float px_unit() {
    return 1.0 / max(min(size.x, size.y), 1.0);
}
// Sharp 1..2 px pinpoint starfield layer on a cell grid scaled to physical aspect.
float star_layer(vec2 uv, float aspect, float density, float thresh, float t, float seed, float px) {
    vec2 g = vec2(uv.x * aspect * density, uv.y * density);
    vec2 id = floor(g);
    float h = hash12(id + vec2(seed * 3.1, 7.9));
    if (h < thresh) return 0.0;
    vec2 f = fract(g);
    vec2 rnd = hash22(id + vec2(seed, seed * 1.73));
    vec2 pos = vec2(0.18, 0.18) + rnd * 0.64;
    vec2 dp = (f - pos) / density;
    float d2 = dot(dp, dp);
    float radius = px * (0.65 + 0.85 * fract(h * 43.17));
    float r2 = radius * radius;
    if (d2 > r2 * 36.0) return 0.0;
    float core = exp(-d2 / r2);
    float halo = 0.22 / (1.0 + d2 / (r2 * 4.5));
    float tw = 0.62 + 0.38 * sin(t * (0.9 + fract(h * 19.3) * 2.2) + h * 62.83);
    float mag = (h - thresh) / (1.0 - thresh);
    return (core + halo) * tw * (0.35 + 0.65 * mag);
}
// Soft, in-tone darkening veil behind the lock screen clock (around (0.5, 0.23)) and login card (0.5, 0.64).
// Uses wide, gentle falloff tinted to the wallpaper accent so there is never a harsh grey cloud.
vec3 lock_readability(vec3 col, vec2 uv, float aspect, float m) {
    if (m <= 0.0001) return col;
    vec2 dc = vec2((uv.x - 0.5) * aspect * 0.52, (uv.y - 0.22) * 0.95);
    float clock_scrim = exp(-dot(dc, dc) * 1.35);
    vec2 dl = vec2((uv.x - 0.5) * aspect * 0.68, (uv.y - 0.64) * 1.10);
    float card_scrim = exp(-dot(dl, dl) * 1.65);
    float light_deepen = (1.0 - u_dark) * 0.44;
    float veil = clamp(m * (0.16 + light_deepen + 0.24 * clock_scrim + 0.14 * card_scrim), 0.0, 0.78);
    vec3 deep_tint = accent_deep(vec3(0.015, 0.018, 0.052), 0.50);
    return mix(col, deep_tint, veil);
}
// Interleaved gradient noise for triangular-PDF dithering (eliminates 8-bit gradient banding).
float ign(vec2 px) {
    return fract(52.9829189 * fract(dot(px, vec2(0.06711056, 0.00583715))));
}
vec4 finish(vec3 c) {
    // Physical pixel coordinates for exact 1:1 grain and TPDF dithering.
    vec2 px = floor(gl_FragCoord.xy);
    float n1 = ign(px);
    float n2 = ign(px + vec2(17.0, 41.0));
    float d = (n1 + n2 - 1.0) * (1.35 / 255.0);
    vec4 col = vec4(clamp(c + d, 0.0, 1.0), 1.0) * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) col = vec4(0.0, 0.2, 0.0, 0.2) + col * 0.8;
#endif
    return col;
}
// GLSL ES 1.00 has no tanh.
float tanh_(float x) {
    float e = exp(2.0 * clamp(x, -10.0, 10.0));
    return (e - 1.0) / (e + 1.0);
}
