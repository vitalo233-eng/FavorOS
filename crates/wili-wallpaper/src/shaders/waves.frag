// Light Waves: a bundle of thin luminous lines flowing across a deep gradient, with a soft
// glow band and drifting sparkles. Calm, slow motion.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.35 + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    vec3 top = mix(vec3(0.62, 0.74, 0.95), vec3(0.02, 0.05, 0.16), u_dark);
    vec3 bot = mix(vec3(0.86, 0.90, 0.99), vec3(0.06, 0.13, 0.36), u_dark);
    vec3 line_col = mix(vec3(0.20, 0.45, 0.95), vec3(0.55, 0.80, 1.00), u_dark);
    vec3 col = mix(top, bot, smoothstep(0.0, 1.0, uv.y));
    float x = uv.x * aspect;
    // Glow band following the bundle centre.
    float centre = 0.58 + 0.10 * sin(x * 1.3 + t * 0.6) + 0.04 * sin(x * 2.7 - t * 0.9);
    col += line_col * exp(-pow((uv.y - centre) / 0.16, 2.0)) * mix(0.10, 0.22, u_dark);
    // 18 thin lines with phase spread.
    for (int i = 0; i < 18; i++) {
        float fi = float(i);
        float k = fi / 17.0;
        float y = centre + (k - 0.5) * (0.10 + 0.05 * sin(x * 0.9 + t * 0.4 + fi))
                + 0.025 * sin(x * (2.0 + k * 1.5) + t * (0.7 + k * 0.5) + fi * 0.8);
        float d = abs(uv.y - y);
        float wline = 0.0014 + 0.0012 * k;
        float a = exp(-d * d / (wline * wline)) * (0.25 + 0.75 * (0.5 + 0.5 * sin(x * 3.0 - t * 1.3 + fi)));
        col += line_col * a * mix(0.35, 0.55, u_dark) * (1.0 - 0.4 * abs(k - 0.5) * 2.0);
    }
    // Sparkles drifting along the bundle.
    for (int i = 0; i < 24; i++) {
        float fi = float(i + 1);
        float sx = fract(hash12(vec2(fi, 3.1)) + t * (0.010 + 0.02 * hash12(vec2(fi, 8.7))));
        float sy = centre + (hash12(vec2(fi, 5.3)) - 0.5) * 0.22;
        vec2 dp = vec2((uv.x - sx) * aspect, uv.y - sy);
        float tw = 0.5 + 0.5 * sin(u_time * (1.0 + hash12(vec2(fi, 1.9)) * 2.0) + fi);
        col += vec3(1.0) * exp(-dot(dp, dp) * 9000.0) * tw * 0.8;
    }
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
