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
uniform float u_overview; // 0..1 overview look (the wallpaper recedes, muted, vignetted)
uniform float u_menu;     // 0..1 app-menu look (frosted glass leaning in, accent-lit)
uniform vec4 u_audio;     // (level, bass, mid, high) smoothed 0..1; all 0 when silent/off
uniform vec4 u_beats;     // ages (s) of the last four bass beats, newest first; 99 = none
uniform float u_bass_time; // seconds integrated over the bass level (grows only with bass)
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// Adaptive frames (see adaptive.rs) use a build of the wallpaper with ADAPTIVE defined.
#if defined(ADAPTIVE)
uniform float u_pass;     // 1 = the sparse pass (one pixel of every block, no grain), 2 = detail
uniform sampler2D u_lines;
uniform sampler2D u_sparse;
uniform sampler2D u_detail;
uniform vec4 u_sparse_uv; // scale.xy, offset.xy: picture position -> sparse texture
#endif

// Physical pixel this fragment stands for (centre). Not gl_FragCoord: the sparse pass draws into
// a smaller target, and fine lines must still land on the pixels of the full picture.
vec2 frag_px() {
    return floor(v_coords * size) + 0.5;
}
vec2 v_coords_raw() {
    return v_coords;
}
// What is the same for a whole column of pixels (or the whole picture) is worked out once per
// column in an adaptive frame: row `i` of a small texture holds `line_at(i)`, which such a
// wallpaper defines; shaders read it through `line_of(i)`. The last rows hold the accent colours.
const float LINE_ROWS = 24.0;
const float ACCENT_ROW = 21.0;
vec4 line_at(float i);
#if defined(ADAPTIVE)
vec4 line_of(float i) {
    return texture2D(u_lines, vec2(v_coords.x, (i + 0.5) / LINE_ROWS));
}
#else
vec4 line_of(float i) {
    return line_at(i);
}
#endif
// A position as two numbers: half floats alone would round it to about half a pixel.
vec2 fine(float y) {
    float h = floor(y * 256.0) / 256.0;
    return vec2(h, y - h);
}
// Amount of the wallpaper's own per-pixel texture (GRAIN) at this spot; it is added at the very
// end, so that the sparse pass can carry the amount instead of a few random samples of it.
float wall_grain = 0.0;

// Overview and menu move the camera, not the scene: overview pulls back (more of the wallpaper,
// smaller), the menu leans in. Every shader reads `v_coords`, so it is redirected here.
vec2 favor_view_uv() {
    float ov = u_overview * u_overview * (3.0 - 2.0 * u_overview);
    float mn = u_menu * u_menu * (3.0 - 2.0 * u_menu);
    return (v_coords - 0.5) * (1.0 + 0.14 * ov - 0.06 * mn) + 0.5;
}
#define v_coords favor_view_uv()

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
// Audio reactivity accessors attenuated smoothly on lock screen, overview, and app menu.
float audio_vis() {
    return (1.0 - 0.72 * clamp(u_lock, 0.0, 1.0))
         * (1.0 - 0.65 * clamp(u_overview, 0.0, 1.0))
         * (1.0 - 0.55 * clamp(u_menu, 0.0, 1.0));
}
float audio_level() { return clamp(u_audio.x, 0.0, 1.0) * audio_vis(); }
float audio_bass()  { return clamp(u_audio.y, 0.0, 1.0) * audio_vis(); }
float audio_mid()   { return clamp(u_audio.z, 0.0, 1.0) * audio_vis(); }
float audio_high()  { return clamp(u_audio.w, 0.0, 1.0) * audio_vis(); }
// A bass beat travelling left to right across the screen: a soft bump at `x` (0..1) that fades
// as it goes. Sum of the last four beats, attenuated like the other audio accessors.
float beat_wave(float x, float speed, float width) {
    float sum = 0.0;
    for (int i = 0; i < 4; i++) {
        float age = i == 0 ? u_beats.x : (i == 1 ? u_beats.y : (i == 2 ? u_beats.z : u_beats.w));
        if (age > 3.0) continue;
        float d = (x - (age * speed - 0.12)) / width;
        sum += exp(-d * d) * exp(-age * 1.1) * smoothstep(0.0, 0.08, age);
    }
    return sum * audio_vis();
}

// Harmonious primary / +42 deg / -36 deg accent triad + deep dark / soft porcelain backdrops.
vec3 accent_hi_at() {
    vec3 base = clamp(mix(u_accent, u_accent * 1.12 + vec3(0.04), 0.45), 0.0, 1.0);
    float am = audio_mid();
    float ah = audio_high();
    // Light follows the mids and highs: richer colour and a slight hue drift during playback.
    if (am + ah > 0.001) {
        float luma = dot(base, vec3(0.299, 0.587, 0.114));
        vec3 richer = mix(vec3(luma), base, 1.0 + 0.18 * am);
        float ang = ah * 0.15;
        vec3 shifted = hue_rot(richer, cos(ang), sin(ang));
        return clamp(shifted * (1.0 + 0.08 * am) + vec3(0.022 * ah), 0.0, 1.0);
    }
    return base;
}
vec3 accent_pos_at() {
    return hue_rot(accent_hi_at(), 0.7431, 0.6691); // +42 deg
}
vec3 accent_neg_at() {
    return hue_rot(accent_hi_at(), 0.8090, -0.5878); // -36 deg
}
#if defined(ADAPTIVE)
vec3 accent_hi() { return line_of(ACCENT_ROW).rgb; }
vec3 accent_pos() { return line_of(ACCENT_ROW + 1.0).rgb; }
vec3 accent_neg() { return line_of(ACCENT_ROW + 2.0).rgb; }
#else
vec3 accent_hi() { return accent_hi_at(); }
vec3 accent_pos() { return accent_pos_at(); }
vec3 accent_neg() { return accent_neg_at(); }
#endif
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
// The same for the width of hairlines. The sparse pass draws them wider: it looks at one pixel in
// four, and a line of one pixel moving along in step with it would never be noticed.
float hair_px() {
#if defined(ADAPTIVE)
    if (u_pass < 1.5) return px_unit() * 2.5;
#endif
    return px_unit();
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
// The overview and menu looks, applied on top of the wallpaper's own colours.
vec3 view_grade(vec3 c) {
    float ov = smoother(u_overview);
    float mn = smoother(u_menu);
    if (ov + mn < 0.0005) return c;
    vec2 q = frag_px() / max(size, vec2(1.0)) - 0.5;
    q.x *= size.x / max(size.y, 1.0);
    float luma = dot(c, vec3(0.299, 0.587, 0.114));
    float vig = smoothstep(0.30, 1.05, length(q));
    // Overview: depth. Muted colour and a wide soft vignette that frames the window thumbnails:
    // deeper toward the edges in the dark theme, misty-light in the light one.
    vec3 o = mix(vec3(luma), c, 0.60);
    vec3 o_dark = mix(o, accent_deep(vec3(0.020, 0.024, 0.060), 0.55), 0.22) * 0.68 * (1.0 - 0.45 * vig);
    vec3 mist = accent_light_bg(vec3(0.94, 0.95, 0.98), 0.60);
    vec3 o_light = mix(mix(o, mist, 0.30), mist, 0.45 * vig);
    o = mix(o_light, o_dark, u_dark);
    // Menu: frosted glass. Colour kept, contrast eased toward a rich accent-deep (dark theme) or
    // a pale accent mist (light theme), with a soft accent light blooming from the centre.
    float soft = 0.5 + 0.5 * smoothstep(0.0, 1.0, luma);
    vec3 f_dark = mix(c, accent_deep(vec3(0.030, 0.034, 0.085), 0.80), 0.50) * (0.78 + 0.22 * soft);
    vec3 f_light = mix(c, accent_light_bg(vec3(0.96, 0.97, 0.99), 0.70), 0.58);
    vec3 frost = mix(f_light, f_dark, u_dark);
    frost += mix(accent_hi(), u_accent, 0.5) * (mix(0.06, 0.13, u_dark) * exp(-dot(q, q) * 2.6));
    c = mix(c, o, ov);
    return mix(c, frost, mn);
}
// Folds: fine paper-linen weave. Dunes: sand.
float paper_weave(vec2 px) {
    px += 0.5;
    return (sin(px.x * 0.65 + px.y * 0.35) + sin(px.x * 0.35 - px.y * 0.65)) * 0.004;
}
float sand_grain(vec2 px) {
    return (ign(px + 0.5) - 0.5) * 0.014;
}
// Physical pixel coordinates for exact 1:1 grain and TPDF dithering.
vec4 dithered(vec3 c) {
    vec2 px = floor(frag_px());
#if defined(GRAIN)
    c += GRAIN(px) * wall_grain;
#endif
    float n1 = ign(px);
    float n2 = ign(px + vec2(17.0, 41.0));
    float d = (n1 + n2 - 1.0) * (1.35 / 255.0);
    return vec4(clamp(c + d, 0.0, 1.0), 1.0) * alpha;
}
vec4 finish(vec3 c) {
    float am = audio_mid();
    float ah = audio_high();
    if (am + ah > 0.001) {
        // Music light (mids and highs only; the bass moves the scene, it does not flash it):
        // an accent glow rising from the bottom edge that follows the mids, and a shimmering haze
        // from above that follows the highs. Added light, never a full-screen brightness jump.
        vec2 q = frag_px() / max(size, vec2(1.0)) - 0.5;
        q.x *= size.x / max(size.y, 1.0);
        float floor_glow = exp(-(q.y + 0.5) * 3.0) * exp(-q.x * q.x * 0.9);
        float centre = exp(-dot(q, q) * 2.4);
        float sky = exp(-(0.5 - q.y) * 2.4);
        float k = mix(0.55, 1.0, u_dark);
        vec3 tint = mix(accent_hi(), accent_pos(), 0.5 + 0.5 * sin(u_time * 0.21));
        c += tint * (floor_glow * 0.20 * am + centre * 0.05 * am) * k;
        c += accent_neg() * (sky * 0.12 * ah) * k;
    }
    c = view_grade(c);
#if defined(ADAPTIVE)
    if (u_pass < 1.5) return vec4(clamp(c, 0.0, 1.0), wall_grain);
#endif
    vec4 col = dithered(c);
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
