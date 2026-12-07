// Shared header for WiLi live-wallpaper pixel shaders (GLSL ES 1.00).
// Smithay provides: varying v_coords (0..1 across the region), uniform size (px), uniform alpha.
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform float u_time;   // seconds
uniform float u_phase;  // extra phase (unlock surge)
uniform float u_lock;   // 0 = desktop, 1 = lock screen
uniform float u_burst;  // 0..1 unlock shockwave, 0 = none
uniform float u_energy; // 0..1 intensity
uniform float u_dark;   // 1 = dark theme, 0 = light
uniform float u_unlock; // 0..1 asymmetric unlock "breath" impulse, 0 at rest/locking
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
    vec2 u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    float a = hash12(i);
    float b = hash12(i + vec2(1.0, 0.0));
    float c = hash12(i + vec2(0.0, 1.0));
    float d = hash12(i + vec2(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
float fbm4(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    for (int i = 0; i < 4; i++) {
        v += a * noise(p);
        p = vec2(0.8 * p.x - 0.6 * p.y, 0.6 * p.x + 0.8 * p.y) * 2.02 + vec2(17.3, 31.7);
        a *= 0.5;
    }
    return v;
}
// Physical-pixel step in normalized Y coordinates (exact 1:1 native sharpness at any scale/rotation).
float px_unit() {
    return 1.0 / max(min(size.x, size.y), 1.0);
}
// Sharp 1..2 px pinpoint starfield layer on a cell grid scaled to physical aspect.
float star_layer(vec2 uv, float aspect, float density, float thresh, float t, float seed, float px) {
    vec2 g = vec2(uv.x * aspect * density, uv.y * density);
    vec2 id = floor(g);
    vec2 f = fract(g);
    vec2 rnd = hash22(id + vec2(seed, seed * 1.73));
    float h = hash12(id + vec2(seed * 3.1, 7.9));
    if (h < thresh) return 0.0;
    vec2 pos = vec2(0.18, 0.18) + rnd * 0.64;
    float d = length(f - pos) / density;
    float radius = px * (0.65 + 0.85 * fract(h * 43.17));
    float core = exp(-d * d / (radius * radius));
    float halo = exp(-d / (radius * 2.8)) * 0.22;
    float tw = 0.62 + 0.38 * sin(t * (0.9 + fract(h * 19.3) * 2.2) + h * 62.83);
    float mag = (h - thresh) / (1.0 - thresh);
    return (core + halo) * tw * (0.35 + 0.65 * mag);
}
// Darkening veil behind the lock screen clock (centred around (0.5, 0.23)) and login card (0.5, 0.64).
// Also deepens light mode toward dark twilight so white lock-screen typography stays legible.
vec3 lock_readability(vec3 col, vec2 uv, float aspect, float m) {
    if (m <= 0.0001) return col;
    vec2 dc = vec2((uv.x - 0.5) * aspect * 0.72, (uv.y - 0.23) * 1.38);
    float clock_scrim = exp(-dot(dc, dc) * 2.6);
    vec2 dl = vec2((uv.x - 0.5) * aspect * 0.88, (uv.y - 0.64) * 1.45);
    float card_scrim = exp(-dot(dl, dl) * 3.0);
    float light_deepen = (1.0 - u_dark) * 0.48;
    float dim = 1.0 - m * (0.20 + light_deepen + 0.38 * clock_scrim + 0.16 * card_scrim);
    return col * clamp(dim, 0.16, 1.0);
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
    // TPDF dither (+/- 1 LSB) + ultra-fine physical-pixel micro-grain (+/- 0.7 LSB) against banding.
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
