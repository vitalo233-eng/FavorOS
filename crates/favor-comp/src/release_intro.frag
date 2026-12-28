// Release intro «1 → UNO» drawn over every output after the first sign-in of a release.
// Timeline (seconds, u_t): screen darkens, a star flickers in the centre, the «1» flies in from
// far away while a nebula opens around it, the «1» becomes the first stroke of «U», then «U»,
// «N», «O» are drawn by a comet with a trail, the word glows, the scene fades to black and the
// desktop comes out of the dark. Coordinates: y up, units of the output height, or on an upright
// screen of as much of its width as the word needs.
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

const float PI = 3.14159265;
const float TAU = 6.2831853;

// Letter geometry (word «UNO», height 0.22, centred).
const float H = 0.11;
const float U_STEM = 0.14;               // left stem of U: from the top down to the arc
const float U_ARC = 0.25132741;          // 0.08 * PI
const float U_LEN = 0.53132741;
const float N_DIAG = 0.27202941;
const float N_LEN = 0.71202941;
const float O_R = 0.11;
const float O_LEN = 0.69115038;          // TAU * O_R
const vec2 WORD_OFF = vec2(0.005, -0.025);

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    vec2 u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x),
               mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y);
}

float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    mat2 m = mat2(1.6, 1.2, -1.2, 1.6);
    for (int i = 0; i < 5; i++) {
        v += a * noise(p);
        p = m * p;
        a *= 0.5;
    }
    return v;
}

float ease_out(float x) { x = clamp(x, 0.0, 1.0); return 1.0 - pow(1.0 - x, 3.0); }
float ease_io(float x) { x = clamp(x, 0.0, 1.0); return x * x * (3.0 - 2.0 * x); }
float win(float t, float a, float b) { return clamp((t - a) / (b - a), 0.0, 1.0); }

vec3 nebula(vec2 uv, float t) {
    vec2 q = uv * 1.35 + vec2(0.012 * t, 0.005 * t);
    vec2 w = vec2(fbm(q + 0.035 * t), fbm(q + vec2(5.2, 1.3) - 0.03 * t));
    float n = fbm(q + 2.0 * w);
    float n2 = fbm(q * 1.9 - 1.4 * w + 3.1);
    float n3 = fbm(q * 0.8 + w * 0.7 + 11.0);
    // Deep space, then violet, blue-teal and rose gas; a warm glow here and there.
    vec3 col = vec3(0.015, 0.02, 0.07);
    col = mix(col, vec3(0.42, 0.10, 0.80), smoothstep(0.30, 0.80, n) * 0.95);
    col = mix(col, vec3(0.04, 0.50, 0.95), smoothstep(0.42, 0.90, n2) * 0.80);
    col += vec3(1.00, 0.28, 0.62) * pow(smoothstep(0.42, 0.95, n * n2 * 1.8), 1.6) * 1.1;
    col += vec3(1.00, 0.62, 0.30) * pow(smoothstep(0.62, 0.92, n3), 3.0) * 0.55;
    col += vec3(0.35, 0.95, 1.00) * pow(smoothstep(0.60, 0.95, n2), 3.0) * 0.7;
    // Dark dust lanes for depth.
    float dust = smoothstep(0.50, 0.80, fbm(q * 2.6 + w * 2.0 + 7.7));
    col *= mix(1.0, 0.45, dust);
    // A luminous galaxy arm across the screen behind the word, brightest near the centre.
    float arm = exp(-pow(uv.y * 1.6 + 0.20 * sin(uv.x * 1.9 + 0.4), 2.0) * 2.4);
    float centre = exp(-dot(uv, uv) * 3.0);
    return col * (0.45 + 1.35 * arm) + vec3(0.45, 0.35, 0.85) * centre * 0.18;
}

vec3 stars(vec2 uv, float t) {
    vec3 c = vec3(0.0);
    for (int l = 0; l < 3; l++) {
        float fl = float(l);
        float s = 38.0 + fl * 52.0;
        vec2 g = uv * s + fl * 17.3;
        vec2 id = floor(g);
        vec2 f = fract(g) - 0.5;
        float h = hash(id + fl * 3.1);
        if (h > 0.74) {
            vec2 off = vec2(hash(id + 1.7), hash(id + 9.1)) - 0.5;
            float d = length(f - off * 0.6);
            float tw = 0.55 + 0.45 * sin(t * (1.3 + 3.0 * hash(id + 4.2)) + h * 40.0);
            float b = (h - 0.74) / 0.26;
            float sz = 0.05 + 0.11 * b;
            vec3 tint_c = mix(vec3(0.70, 0.82, 1.0), vec3(1.0, 0.86, 0.72), hash(id + 2.3));
            c += tint_c * (smoothstep(sz, 0.0, d) + exp(-d * 18.0) * 0.12) * b * tw * 1.4 / (1.0 + fl * 0.6);
        }
    }
    return c;
}

// Four-pointed sparkle with a soft core (d: offset from its centre).
vec3 flare(vec2 d, float k) {
    float r2 = dot(d, d);
    float core = 0.00025 / (r2 + 0.00004);
    float spikes = exp(-abs(d.y) * 520.0) * exp(-abs(d.x) * 9.0)
                 + exp(-abs(d.x) * 520.0) * exp(-abs(d.y) * 9.0);
    vec2 r = vec2(d.x + d.y, d.x - d.y) * 0.7071;
    float diag = exp(-abs(r.y) * 700.0) * exp(-abs(r.x) * 22.0)
               + exp(-abs(r.x) * 700.0) * exp(-abs(r.y) * 22.0);
    return (vec3(0.85, 0.92, 1.0) * core + vec3(0.65, 0.85, 1.0) * (spikes * 0.9 + diag * 0.35)) * k;
}

// Closest point of a partly drawn segment: (distance, arc length of that point).
vec2 seg(vec2 p, vec2 a, vec2 b, float s0, float drawn) {
    vec2 ab = b - a;
    float l = length(ab);
    float hmax = clamp((drawn - s0) / l, 0.0, 1.0);
    if (hmax <= 0.0) return vec2(1e3, 0.0);
    float h = clamp(dot(p - a, ab) / (l * l), 0.0, hmax);
    return vec2(length(p - a - ab * h), s0 + h * l);
}

// The same for a circular arc from angle a0 sweeping sw (radians, sign = direction).
vec2 arc(vec2 p, vec2 c, float r, float a0, float sw, float s0, float drawn) {
    float len = abs(sw) * r;
    float fmax = clamp((drawn - s0) / len, 0.0, 1.0);
    if (fmax <= 0.0) return vec2(1e3, 0.0);
    vec2 d = p - c;
    float rel = mod((atan(d.y, d.x) - a0) * sign(sw), TAU);
    float f = rel / abs(sw);
    if (f <= fmax) return vec2(abs(length(d) - r), s0 + f * len);
    vec2 e0 = c + r * vec2(cos(a0), sin(a0));
    float ae = a0 + sw * fmax;
    vec2 e1 = c + r * vec2(cos(ae), sin(ae));
    float d0 = length(p - e0);
    float d1 = length(p - e1);
    return d0 < d1 ? vec2(d0, s0) : vec2(d1, s0 + fmax * len);
}

vec2 closer(vec2 a, vec2 b) { return a.x < b.x ? a : b; }

vec2 u_path(vec2 p, float drawn, float stem_x, float stem_bottom) {
    vec2 m = seg(p, vec2(stem_x, H), vec2(stem_x, stem_bottom), 0.0, drawn);
    m = closer(m, arc(p, vec2(-0.24, -0.03), 0.08, PI, PI, U_STEM, drawn));
    m = closer(m, seg(p, vec2(-0.16, -0.03), vec2(-0.16, H), U_STEM + U_ARC, drawn));
    return m;
}

vec2 u_point(float s) {
    if (s < U_STEM) return vec2(-0.32, H - s);
    if (s < U_STEM + U_ARC) {
        float a = PI + (s - U_STEM) / 0.08;
        return vec2(-0.24, -0.03) + 0.08 * vec2(cos(a), sin(a));
    }
    return vec2(-0.16, -0.03 + (s - U_STEM - U_ARC));
}

vec2 n_path(vec2 p, float drawn) {
    vec2 m = seg(p, vec2(-0.09, -H), vec2(-0.09, H), 0.0, drawn);
    m = closer(m, seg(p, vec2(-0.09, H), vec2(0.07, -H), 0.22, drawn));
    m = closer(m, seg(p, vec2(0.07, -H), vec2(0.07, H), 0.22 + N_DIAG, drawn));
    return m;
}

vec2 n_point(float s) {
    if (s < 0.22) return vec2(-0.09, -H + s);
    if (s < 0.22 + N_DIAG) return mix(vec2(-0.09, H), vec2(0.07, -H), (s - 0.22) / N_DIAG);
    return vec2(0.07, -H + (s - 0.22 - N_DIAG));
}

vec2 o_point(float s) {
    float a = PI * 0.5 + s / O_R;
    return vec2(0.20, 0.0) + O_R * vec2(cos(a), sin(a));
}

// «FavorOS» label above the word: monoline glyphs in units of the cap height (baseline 0,
// cap 1, x-height 0.7). Distance from p to the glyph of letter i.
float circ(vec2 p, vec2 c, float r) { return abs(length(p - c) - r); }
float sdl(vec2 p, vec2 a, vec2 b) {
    vec2 ab = b - a;
    float h = clamp(dot(p - a, ab) / dot(ab, ab), 0.0, 1.0);
    return length(p - a - ab * h);
}
float label_glyph(vec2 p, int i) {
    if (i == 0) { // F
        return min(sdl(p, vec2(0.0, 0.0), vec2(0.0, 1.0)),
               min(sdl(p, vec2(0.0, 1.0), vec2(0.55, 1.0)), sdl(p, vec2(0.0, 0.52), vec2(0.45, 0.52))));
    } else if (i == 1) { // a
        return min(circ(p, vec2(0.35, 0.35), 0.35), sdl(p, vec2(0.70, 0.0), vec2(0.70, 0.70)));
    } else if (i == 2) { // v
        return min(sdl(p, vec2(0.0, 0.7), vec2(0.33, 0.0)), sdl(p, vec2(0.33, 0.0), vec2(0.66, 0.7)));
    } else if (i == 3) { // o
        return circ(p, vec2(0.35, 0.35), 0.35);
    } else if (i == 4) { // r
        return min(sdl(p, vec2(0.0, 0.0), vec2(0.0, 0.7)), arc(p, vec2(0.40, 0.30), 0.40, PI, -PI * 0.5, 0.0, 1e3).x);
    } else if (i == 5) { // O
        return circ(p, vec2(0.5, 0.5), 0.5);
    }
    // S: two bowls
    return min(arc(p, vec2(0.28, 0.75), 0.25, 0.45, 4.26, 0.0, 1e3).x,
               arc(p, vec2(0.28, 0.25), 0.25, PI * 0.5, -4.26, 0.0, 1e3).x);
}

// The label: letters come in one by one from the left, rising slightly, white with a cool tint.
vec3 label(vec2 wp, float t) {
    const float CAP = 0.046;
    const float GAP = 0.36;
    vec2 base = vec2(-0.153, 0.150);  // left end of the baseline (6.7 units wide, centred)
    vec3 c = vec3(0.0);
    float x = 0.0;
    for (int i = 0; i < 7; i++) {
        float wdt = i == 0 ? 0.55 : i == 1 ? 0.70 : i == 2 ? 0.66 : i == 3 ? 0.70 : i == 4 ? 0.45 : i == 5 ? 1.0 : 0.53;
        float k = ease_out(win(t, 7.75 + float(i) * 0.09, 8.35 + float(i) * 0.09));
        if (k > 0.0) {
            vec2 q = (wp - base) / CAP - vec2(x, -0.35 * (1.0 - k));
            float d = label_glyph(q, i) * CAP;
            float core = smoothstep(0.0034, 0.0010, d);
            float halo = exp(-d / 0.006) * 0.35;
            c += (vec3(0.92, 0.96, 1.0) * core * 0.9 + vec3(0.45, 0.70, 1.0) * halo) * k;
        }
        x += wdt + GAP;
    }
    return c;
}

// Colour of a glowing stroke: white-hot core, coloured halo, brighter towards the comet head.
vec3 stroke(float d, float s, float head, float tk, float x, float energy) {
    float w = 0.0072;
    vec3 tint_c = mix(vec3(0.30, 0.85, 1.0), vec3(0.85, 0.45, 1.0), clamp(x * 1.6 + 0.5, 0.0, 1.0));
    // The comet's trail brightens only the line itself (not the wide halo, where the jump between
    // two strokes' arc lengths would show as a seam) and fades once the letter is complete.
    float trail = exp(-max(head - s, 0.0) * 7.0) * tk;
    float core = smoothstep(w, w * 0.25, d);
    float inner = exp(-d / (w * 1.6));
    float halo = inner * 0.55 + exp(-d / (w * 6.0)) * 0.30;
    vec3 c = mix(tint_c, vec3(1.0), 0.55 + 0.4 * trail) * core * (0.95 + 0.8 * trail);
    c += tint_c * (halo * 1.1 + inner * trail * 1.2);
    return c * energy;
}

void main() {
    float t = u_t;
    vec2 p = v_coords * size;
    vec2 uv = (p - size * 0.5) / min(size.y, size.x / 0.86);
    uv.y = -uv.y;

    // Phases.
    float cover = ease_io(win(t, 0.0, 0.8)) * (1.0 - ease_io(win(t, 10.3, 11.3)));
    float scene_out = 1.0 - ease_io(win(t, 9.4, 10.3));
    float cosmos = ease_io(win(t, 2.0, 3.8));
    float approach = win(t, 1.7, 3.1);
    float morph = ease_io(win(t, 4.1, 5.0));
    float u_draw = mix(U_STEM, U_LEN, ease_io(win(t, 5.0, 6.0)));
    float n_draw = N_LEN * ease_io(win(t, 5.9, 6.9));
    float o_draw = O_LEN * ease_io(win(t, 6.8, 7.8));

    // Slow flight forward through space.
    float fly = 1.0 - 0.22 * ease_io(win(t, 1.8, 10.3));
    vec2 suv = uv * fly;

    vec3 col = vec3(0.0);
    col += nebula(suv, t) * cosmos;
    col += stars(suv, t) * (0.25 + 0.75 * cosmos) * smoothstep(0.6, 1.6, t);

    // The first star: flickers in the centre, then the «1» comes out of it.
    float star = smoothstep(0.9, 1.35, t) * (1.0 - smoothstep(2.2, 3.0, t));
    float flick = 0.75 + 0.25 * sin(t * 17.0) * sin(t * 5.3 + 1.0);
    col += flare(uv, star * flick * (1.0 + 1.5 * smoothstep(1.4, 1.9, t)));

    vec2 wp = uv - WORD_OFF;
    vec2 head_pos = vec2(0.0);
    float head_k = 0.0;

    if (t < 5.0) {
        // «1»: flies in, rests, then slides into the left stem of «U».
        float sc = mix(0.02, 1.45, ease_out(approach)) * mix(1.0, 1.0 / 1.45, morph);
        float x0 = mix(0.0, -0.32, morph);
        vec2 q = (wp - vec2(x0, 0.0)) / sc;
        // Local glyph around its stem (stem at x = 0 in q space); flag and foot melt into it.
        float shrink = 1.0 - morph;
        float bottom = mix(-H, -0.03, morph);
        vec2 m = seg(q, vec2(0.0, H), vec2(0.0, bottom), 0.0, 1.0);
        if (shrink > 0.01) {
            m = closer(m, seg(q, vec2(0.0, H), vec2(0.0, H) + shrink * vec2(-0.06, -0.045), 0.0, 1.0));
            m = closer(m, seg(q, vec2(-0.05 * shrink, bottom), vec2(0.05 * shrink, bottom), 0.0, 1.0));
        }
        float energy = smoothstep(1.7, 2.3, t) * (1.0 + 0.25 * sin(t * 3.0) * (1.0 - morph));
        float d = m.x * sc;
        col += stroke(d, 1.0, 1.0, 0.0, -0.32 + 0.32 * (1.0 - morph), energy * (approach < 1.0 ? mix(2.0, 1.0, approach) : 1.0));
        // Shock ring when it arrives.
        float rt = t - 3.0;
        if (rt > 0.0) {
            float rr = rt * 0.75;
            float ring = exp(-pow((length(uv) - rr) / 0.012, 2.0)) * exp(-rt * 2.2);
            col += mix(vec3(0.3, 0.8, 1.0), vec3(0.9, 0.4, 1.0), 0.5 + 0.5 * sin(atan(uv.y, uv.x) * 3.0 + t)) * ring * 1.2;
        }
    } else {
        vec2 mu = u_path(wp, u_draw, -0.32, -0.03);
        col += stroke(mu.x, mu.y, u_draw, 1.0 - win(t, 6.0, 6.5), wp.x, 1.0);
        if (n_draw > 0.0) {
            vec2 mn = n_path(wp, n_draw);
            col += stroke(mn.x, mn.y, n_draw, 1.0 - win(t, 6.9, 7.4), wp.x, 1.0);
        }
        if (o_draw > 0.0) {
            vec2 mo = arc(wp, vec2(0.20, 0.0), O_R, PI * 0.5, TAU, 0.0, o_draw);
            col += stroke(mo.x, mo.y, o_draw, 1.0 - win(t, 7.8, 8.3), wp.x, 1.0);
        }
        // The comet head of the letter being drawn.
        if (t < 6.0) { head_pos = u_point(u_draw); head_k = win(t, 5.0, 5.1) * (1.0 - win(t, 5.95, 6.05)); }
        else if (t < 6.9) { head_pos = n_point(n_draw); head_k = win(t, 5.9, 6.0) * (1.0 - win(t, 6.85, 6.95)); }
        else { head_pos = o_point(o_draw); head_k = win(t, 6.8, 6.9) * (1.0 - win(t, 7.75, 7.9)); }
        col += flare(wp - head_pos, head_k * 0.55);
        // The finished word: a light sweep and a soft bloom.
        float sw = win(t, 7.9, 8.8);
        if (sw > 0.0 && sw < 1.0) {
            float bx = mix(-0.55, 0.55, sw);
            vec2 all_m = closer(closer(u_path(wp, U_LEN, -0.32, -0.03), n_path(wp, N_LEN)),
                                arc(wp, vec2(0.20, 0.0), O_R, PI * 0.5, TAU, 0.0, O_LEN));
            float glint = exp(-pow((wp.x - bx) * 9.0, 2.0)) * exp(-all_m.x / 0.01);
            col += vec3(1.0) * glint * 0.9;
        }
        if (t > 7.7) col += label(wp, t);
        float bloom = exp(-pow((t - 7.9) * 2.2, 2.0));
        col += vec3(0.35, 0.5, 1.0) * bloom * 0.25 * exp(-length(wp * vec2(0.8, 2.2)) * 3.0);
    }

    // Vignette, gentle tone mapping, fade.
    col *= 1.0 - 0.45 * dot(uv * 0.9, uv * 0.9);
    col = 1.0 - exp(-col * 1.15);
    col *= scene_out;

    vec4 out_col = vec4(col * cover, cover) * alpha;
#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        out_col = vec4(0.0, 0.2, 0.0, 0.2) + out_col * 0.8;
    }
#endif
    gl_FragColor = out_col;
}
