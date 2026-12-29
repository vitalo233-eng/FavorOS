// The shell answers a pen that is not connected yet: a wave of light from its point over the whole
// screen, then sparks that fly from the point to the card. Lengths in heights of the screen.
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform float alpha;
uniform vec2 u_origin;
uniform vec2 u_card;
uniform vec3 u_color;
uniform vec3 u_second;
uniform float u_radius;
uniform float u_way;
uniform float u_gather;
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

void main() {
    float wide = size.x / max(size.y, 1.0);
    vec2 p = v_coords * vec2(wide, 1.0);
    vec2 v = p - u_origin;
    float r = length(v);
    float light = 0.0;
    float white = 0.0;
    vec3 hue = mix(u_color, u_second, 0.5 + 0.5 * sin(atan(v.y, v.x) * 2.0 + r * 4.0));

    if (u_way > 0.0 && u_way < 1.0) {
        float fade = 1.0 - smoothstep(0.55, 1.0, u_way);
        float d = r - u_radius;
        // A thin crest, a second one behind it, a halo and a veil of colour that stays a moment.
        float crest = bell(d / 0.0055);
        float wake = d < 0.0 ? exp(d * 7.0) : 0.0;
        float wave = crest * 0.75 + bell(d / 0.05) * 0.30 + bell((d + 0.07) / 0.008) * 0.24 + wake * 0.13;
        // The flash under the point.
        float flash = exp(-r * r * 900.0) * (1.0 - smoothstep(0.0, 0.35, u_way));
        // The edges of the screen light up where the wave comes to them.
        vec2 e = min(p, vec2(wide, 1.0) - p);
        float edge = exp(-min(e.x, e.y) * 42.0) * bell((d + 0.05) / 0.16);
        light = (wave + edge * 0.6) * fade + flash;
        white = crest * 0.75 * fade + flash;
    }

    if (u_gather > 0.0 && u_gather < 1.0) {
        vec2 way = u_card - u_origin;
        float len = max(length(way), 0.0001);
        vec2 along = way / len;
        vec2 across = vec2(-along.y, along.x);
        // Only near the way of the sparks.
        float x = dot(v, along);
        float y = dot(v, across);
        if (abs(y) < 0.30 && x > -0.1 && x < len + 0.1) {
            for (int i = 0; i < 18; i++) {
                float n = float(i);
                float a = hash(vec2(n, 1.7));
                float b = hash(vec2(n, 5.3));
                float t = clamp((u_gather - a * 0.40) / 0.60, 0.0, 1.0);
                float s = t * t * (3.0 - 2.0 * t);
                vec2 at = vec2(len * s, (b - 0.5) * 0.44 * sin(3.14159 * s));
                vec2 q = vec2(x, y) - at;
                float seen = smoothstep(0.0, 0.08, t) * (1.0 - smoothstep(0.90, 1.0, t));
                // Longer along its way when it is fast.
                q.x /= 1.0 + 5.0 * t * (1.0 - t);
                float k = dot(q, q);
                float core = exp(-k * 90000.0) * seen;
                light += (core + exp(-k * 5000.0) * 0.30) * seen;
                white += core;
            }
        }
    }

    light = clamp(light, 0.0, 1.0);
    vec3 rgb = mix(hue, vec3(1.0), clamp(white, 0.0, 1.0)) * light;
    // No steps in the wide glow.
    float grain = (hash(v_coords * size * 0.37) - 0.5) / 255.0;
    // A part of it only brightens what lies below.
    vec4 color = vec4(max(rgb + grain * step(0.004, light), 0.0), light * 0.8) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif
    gl_FragColor = color;
}
