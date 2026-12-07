// Light Waves: 20 ultra-crisp 1-2 px luminous silk threads flowing across a deep gradient,
// interference shimmer nodes, and pinpoint diamond sparkles.
// Lock: waves calm into a tranquil flat swell and glide downward, leaving a clean sky for the clock.
// Unlock: buoyant upward breath lifts the bundle with a shimmering crest highlight.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.34 + u_phase * 2.5;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    float lm = m * 0.88;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 top = mix(vec3(0.62, 0.76, 0.96), vec3(0.015, 0.04, 0.14), dark_mix);
    vec3 bot = mix(vec3(0.88, 0.92, 0.99), vec3(0.05, 0.12, 0.34), dark_mix);
    vec3 line_a = mix(vec3(0.14, 0.42, 0.92), vec3(0.42, 0.78, 1.00), dark_mix);
    vec3 line_b = mix(vec3(0.45, 0.32, 0.90), vec3(0.62, 0.54, 1.00), dark_mix);
    vec3 col = mix(top, bot, smoothstep(0.0, 1.0, uv.y));

    // Faint high-altitude star dust in dark/lock mode for crisp upper-sky texture.
    if (dark_mix > 0.1) {
        float st = star_layer(uv, aspect, 44.0, 0.965, u_time, 9.1, px);
        col += vec3(0.75, 0.88, 1.0) * st * 0.42 * dark_mix * smoothstep(0.75, 0.05, uv.y);
    }

    // Lock calms wave amplitude and glides the bundle down to y = 0.82; unlock swells gently upward.
    float calm = 1.0 - 0.76 * m;
    float centre = mix(0.55, 0.83, m) - 0.045 * ub * sin(uv.x * 3.14159)
                 + (0.095 * calm) * sin(x * 1.25 + t * 0.55)
                 + (0.036 * calm) * sin(x * 2.65 - t * 0.82);

    // Soft glowing mist hugging the bundle centre.
    float band_w = mix(0.15, 0.09, m);
    col += mix(line_a, line_b, 0.35) * exp(-pow((uv.y - centre) / band_w, 2.0))
         * mix(0.09, 0.22, dark_mix) * (1.0 - 0.45 * m + 0.35 * ub);

    // 20 physical-pixel-crisp luminous silk filaments (0.9..1.8 px wide).
    float spread = mix(0.11, 0.038, m) * (1.0 + 0.16 * ub);
    for (int i = 0; i < 20; i++) {
        float fi = float(i);
        float k = fi / 19.0;
        float y = centre
                + (k - 0.5) * (spread + 0.048 * calm * sin(x * 0.92 + t * 0.38 + fi * 0.65))
                + (0.024 * calm) * sin(x * (1.9 + k * 1.65) + t * (0.68 + k * 0.45) + fi * 0.85);
        float d = abs(uv.y - y);
        // Razor-sharp 1.0..1.7 px thread core + delicate micro-halo.
        float w_core = px * (0.95 + 0.75 * abs(k - 0.5) * 2.0);
        float core = exp(-(d * d) / (w_core * w_core));
        float halo = exp(-d / (w_core * 4.5)) * 0.18;
        float shimmer = 0.30 + 0.70 * (0.5 + 0.5 * sin(x * 3.4 - t * 1.25 + fi * 1.1));
        float edge_fade = 1.0 - 0.42 * abs(k - 0.5) * 2.0;
        vec3 lc = mix(line_a, line_b, k);
        lc = mix(lc, vec3(0.95, 0.99, 1.0), core * (0.35 + 0.30 * ub));
        float amp = (core * 0.78 + halo) * shimmer * edge_fade * mix(0.40, 0.66, dark_mix)
                  * (1.0 - 0.40 * m + 0.42 * ub);
        if (dark_mix < 0.45) {
            col = mix(col, lc, clamp(amp * 0.65, 0.0, 0.85));
        } else {
            col += lc * amp;
        }
    }

    // Crisp 1-2 px diamond sparkles drifting along the wave bundle.
    for (int i = 0; i < 26; i++) {
        float fi = float(i + 1);
        float sx = fract(hash12(vec2(fi, 3.1)) + t * (0.009 + 0.018 * hash12(vec2(fi, 8.7))) * (0.35 + 0.65 * calm));
        float sy = centre + (hash12(vec2(fi, 5.3)) - 0.5) * mix(0.20, 0.08, m)
                 - ub * 0.04 * hash12(vec2(fi, 2.7));
        vec2 dp = vec2((uv.x - sx) * aspect, uv.y - sy);
        float d2 = dot(dp, dp);
        float r_px = px * 1.35;
        float core = exp(-d2 / (r_px * r_px));
        // Subtle 4-point micro-glint cross (1 px arms).
        float glint = exp(-abs(dp.x) / (px * 0.85)) * exp(-abs(dp.y) / (px * 6.5))
                    + exp(-abs(dp.y) / (px * 0.85)) * exp(-abs(dp.x) / (px * 6.5));
        float tw = 0.45 + 0.55 * sin(u_time * (1.1 + hash12(vec2(fi, 1.9)) * 2.2) + fi);
        col += vec3(0.90, 0.97, 1.0) * (core * 0.90 + glint * 0.22) * tw
             * (1.0 - 0.45 * m + 0.55 * ub);
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
