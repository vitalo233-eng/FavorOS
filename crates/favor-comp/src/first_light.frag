// The first sight of a new desktop: out of the dark a star lights up, bursts, and a ring of light
// runs outwards with the desktop inside. Seconds: u_t. Coordinates: y up, units of the shorter side.
// The result is a cover over the desktop, colours multiplied by alpha.
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform float u_t;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}
float win(float t, float a, float b) { return clamp((t - a) / (b - a), 0.0, 1.0); }
float ease_io(float x) { return x * x * (3.0 - 2.0 * x); }

void main() {
    float t = u_t;
    vec2 uv = (v_coords - 0.5) * size / min(size.x, size.y);
    uv.y = -uv.y;
    float d = length(uv);
    float a = atan(uv.y, uv.x);
    float corner = 0.5 * length(size) / min(size.x, size.y);

    // The ring starts from the burst, runs fast and slows down past the corners.
    float run = win(t, 0.75, 3.05);
    float grown = 1.0 - pow(1.0 - run, 2.2);
    float r = grown * (corner + 0.55) - 0.02;
    // Its edge is alive: tongues of light, calmer as it grows.
    float wave = 0.030 * sin(a * 5.0 + t * 3.1) + 0.018 * sin(a * 11.0 - t * 4.7) + 0.010 * sin(a * 23.0 + t * 7.0);
    float e = d - r - wave * grown * (1.3 - grown);

    float wide = 0.05 + 0.20 * grown;
    float cover = run > 0.0 ? smoothstep(-wide * 0.35, wide * 0.55, e) : 1.0;

    vec3 blue = vec3(0.22, 0.74, 0.97);
    vec3 violet = vec3(0.55, 0.36, 0.96);
    vec3 rose = vec3(0.93, 0.28, 0.60);
    float hue = 0.5 + 0.5 * sin(a + t * 1.3 + 2.0 * d);
    vec3 ink = mix(mix(blue, violet, hue), rose, 0.45 * (0.5 + 0.5 * sin(a * 2.0 - t)));

    vec3 col = vec3(0.0);
    float live = run > 0.0 ? 1.0 - ease_io(win(t, 2.1, 3.05)) : 0.0;
    // The rim: a white-hot line, colour around it, a long glow ahead of it.
    col += vec3(1.0) * exp(-pow(e / 0.010, 2.0)) * live;
    col += ink * exp(-pow(e / 0.045, 2.0)) * 1.3 * live;
    col += ink * exp(-max(e, 0.0) * 5.0) * step(0.0, e) * 0.45 * live;
    // Behind it the air still shines for a moment.
    col += ink * exp(min(e, 0.0) * 7.0) * step(e, 0.0) * 0.40 * live;

    // The star: born, trembling, bursting.
    float born = ease_io(win(t, 0.0, 0.7)) * (1.0 - win(t, 0.75, 1.15));
    float burst = win(t, 0.62, 0.78) * (1.0 - ease_io(win(t, 0.78, 1.5)));
    float shine = born * (0.8 + 0.2 * sin(t * 31.0)) + 3.2 * burst;
    col += vec3(0.85, 0.93, 1.0) * shine * 0.010 / (d * d * 14.0 + 0.010);
    col += blue * shine * 0.012 / (abs(uv.y) * 22.0 + 0.03) * exp(-abs(uv.x) * (7.0 - 3.5 * burst));
    col += violet * shine * 0.006 / (abs(uv.x) * 22.0 + 0.03) * exp(-abs(uv.y) * (9.0 - 4.0 * burst));
    // Rays out of the burst.
    float ray = pow(0.5 + 0.5 * sin(a * 9.0 + sin(a * 4.0) * 2.0), 6.0) + 0.7 * pow(0.5 + 0.5 * sin(a * 17.0 + 1.7), 9.0);
    col += ink * ray * burst * exp(-d * 2.6) * 0.8;

    // Sparks carried by the ring.
    vec2 cell = vec2(floor(a * 14.0), 0.0);
    for (int i = 0; i < 3; i++) {
        float k = float(i);
        float h = hash(cell + vec2(3.1 + k, 7.7 * k + 1.0));
        float sa = (cell.x + 0.2 + 0.6 * h) / 14.0;
        float sr = max(r, 0.0) * (0.74 + 0.40 * hash(cell + vec2(k, 19.0)));
        vec2 q = uv - sr * vec2(cos(sa), sin(sa));
        float glitter = 0.4 + 0.6 * sin(t * (18.0 + 14.0 * h) + h * 40.0);
        col += mix(vec3(1.0), ink, 0.5) * exp(-dot(q, q) * (30000.0 - 15000.0 * h)) * max(glitter, 0.0) * live * 1.6;
    }

    col = 1.0 - exp(-col * 1.25);
    // Light over the open desktop adds to it, over the dark it is all there is.
    float shown = max(cover, max(col.r, max(col.g, col.b)) * 0.55 * live);
    vec4 out_col = vec4(col, shown) * alpha * (1.0 - win(t, 2.95, 3.15));
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
