// The light of the fingerprint reader. Lengths in heights of the screen.
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_origin;
uniform vec3 u_color;
uniform vec3 u_second;
uniform float u_charge;
uniform float u_wrong;
uniform vec2 u_refused;
uniform float u_radius;
uniform float u_way;
uniform float u_time;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float bell(float x) {
    return exp(-x * x);
}

// Sparks: one in some of the cells of a grid around the reader.
float sparks(float r, float ang, float cells, float drift) {
    vec2 g = vec2(ang * cells, r * 26.0 - drift);
    vec2 id = floor(g);
    float n = hash(id);
    vec2 at = vec2(0.25 + 0.5 * hash(id + 7.1), 0.25 + 0.5 * hash(id + 3.7));
    vec2 d = (fract(g) - at) * vec2(max(r, 0.05) * 6.2831853 * 26.0 / cells, 1.0);
    float twinkle = 0.55 + 0.45 * sin(u_time * 14.0 + n * 40.0);
    return step(0.62, n) * exp(-dot(d, d) * 90.0) * twinkle;
}

void main() {
    vec2 p = v_coords * vec2(size.x / max(size.y, 1.0), 1.0);
    vec2 v = p - u_origin;
    float r = length(v);
    float ang = atan(v.y, v.x);
    float on = step(0.0001, u_way);

    // Two colours that turn slowly around the reader.
    float turn = 0.5 + 0.5 * sin(ang * 3.0 + r * 5.0 - u_time * 2.2);
    vec3 hue = mix(u_color, u_second, turn);

    // The finger lies there: a bright heart, a wide glow, rings that leave it.
    float breath = 0.92 + 0.08 * sin(u_time * 7.0);
    float heart = exp(-r * r * 420.0);
    float glow = exp(-r * 8.5) * 0.55 * breath;
    float rings = 0.0;
    for (int i = 0; i < 3; i++) {
        float ph = fract(u_time * 0.85 + float(i) / 3.0);
        float d = (r - ph * 0.40) / (0.006 + 0.012 * ph);
        rings += exp(-d * d) * (1.0 - ph) * (1.0 - ph) * 0.55;
    }
    float rays = pow(0.5 + 0.5 * sin(ang * 23.0 + sin(ang * 7.0 + u_time * 1.7) * 2.5), 5.0) * exp(-r * 11.0) * 0.32;
    float charge = (heart * 0.9 + glow + rings + rays) * u_charge;

    // The wrong finger.
    float bad = (exp(-r * 6.5) * 0.75 + bell((r - 0.16) / 0.012) * 0.35) * u_wrong;
    // It sends a red wave over the lock screen: a hot crest, two that follow, a glow behind them.
    // u_refused: how far it is, how strong it still is.
    float hot = 0.0;
    if (u_refused.y > 0.0) {
        float shiver = sin(ang * 13.0 + u_time * 9.0) * 0.004 + sin(ang * 29.0 - u_time * 13.0) * 0.002;
        float w = r - u_refused.x - shiver;
        hot = bell(w / 0.010) * u_refused.y;
        float tail = w < 0.0 ? exp(w * 5.0) : 0.0;
        bad += (hot * 0.85 + bell(w / 0.055) * 0.42 + tail * 0.26 + bell((w + 0.075) / 0.009) * 0.34 + bell((w + 0.14) / 0.008) * 0.18) * u_refused.y;
    }

    // The wave: a thin white crest, a halo, a veil of colour and sparks behind it.
    float fade = on * (1.0 - smoothstep(0.80, 1.0, u_way));
    float ripple = sin(ang * 9.0 + u_time * 5.0) * 0.004 + sin(ang * 17.0 - u_time * 4.0) * 0.0015;
    float d = r - u_radius - ripple * smoothstep(0.0, 0.3, u_radius);
    float crest = exp(-d * d * 9000.0);
    float halo = exp(-d * d * 260.0);
    float wake = d < 0.0 ? exp(d * 6.5) : 0.0;
    float second = bell((d + 0.085) / 0.011) * 0.30;
    float dust = d < 0.03 ? sparks(r, ang / 6.2831853 + 0.5, 140.0, u_time * 3.0) * exp(min(d, 0.0) * 5.0) : 0.0;
    float wave = crest * 0.95 + halo * 0.38 + wake * 0.20 + second + dust * 0.95;

    // What is not reached yet gets darker, so that the wave has something to clear.
    float veil = max(u_charge * 0.22 * (1.0 - on), on * 0.34 * smoothstep(0.0, 0.10, d)) * (1.0 - smoothstep(0.7, 1.0, u_way));

    float light = clamp(charge * mix(1.0, 0.6, on) + wave * fade, 0.0, 1.0);
    float white = clamp(heart * u_charge * 0.85 + (crest * 0.9 + dust * 0.6) * fade, 0.0, 1.0);
    vec3 rgb = mix(hue, vec3(1.0), white) * light;
    float a = light;
    float red = clamp(bad, 0.0, 0.85);
    rgb = rgb * (1.0 - red) + mix(vec3(1.0, 0.20, 0.25), vec3(1.0, 0.80, 0.76), hot * 0.8) * red;
    a = a * (1.0 - red) + red;
    a = a + veil * (1.0 - a);
    // No steps in the wide glow.
    float grain = (hash(v_coords * size * 0.37) - 0.5) / 255.0;
    vec4 color = vec4(max(rgb + grain * step(0.004, a), 0.0), a) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif
    gl_FragColor = color;
}
