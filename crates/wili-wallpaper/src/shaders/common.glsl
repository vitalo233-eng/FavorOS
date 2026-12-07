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
// Interleaved gradient noise for dithering (removes 8-bit banding).
float ign(vec2 px) {
    return fract(52.9829189 * fract(dot(px, vec2(0.06711056, 0.00583715))));
}
vec4 finish(vec3 c) {
    vec2 px = v_coords * size;
    float d = (ign(px) + ign(px + vec2(17.0, 41.0)) - 1.0) / 255.0;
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
