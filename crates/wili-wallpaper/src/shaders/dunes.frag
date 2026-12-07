// Dunes: sweeping desert ridges with razor-sharp 1.1 px wind-carved crests, fine sand ripple
// micro-striations, crisp 1.5 px sunlit rims, drifting dust sparkles and clear celestial disc.
// Lock: the desert wind calms, sand deepens into cool twilight indigo-umber, and stars emerge.
// Unlock: a warm golden desert breeze sweeps luminous light across the crests with dust shimmer.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x_asp = uv.x * aspect;

    // Lock cools & darkens both themes into tranquil desert nightfall.
    float dark_mix = clamp(u_dark + m * 0.90 * (1.0 - u_dark), 0.0, 1.0);
    vec3 sky_top_base = mix(vec3(0.48, 0.65, 0.92), vec3(0.025, 0.035, 0.105), u_dark);
    vec3 sky_low_base = mix(vec3(0.99, 0.78, 0.62), vec3(0.22, 0.13, 0.32), u_dark);
    vec3 sky_top = mix(sky_top_base, vec3(0.012, 0.018, 0.062), m);
    vec3 sky_low = mix(sky_low_base, vec3(0.085, 0.068, 0.165), m);
    vec3 sun_day = mix(vec3(1.0, 0.94, 0.78), vec3(0.84, 0.80, 0.98), u_dark);
    vec3 sun = mix(sun_day, vec3(0.68, 0.76, 0.95), m);

    float st = clamp(uv.y / 0.56, 0.0, 1.0);
    vec3 col = mix(sky_top, sky_low, st * st);

    // Crisp desert starfield emerging in the night sky.
    float star_vis = clamp(u_dark * 0.55 + m * 0.95, 0.0, 1.0) * (1.0 - 0.30 * ub);
    if (star_vis > 0.05) {
        float s1 = star_layer(uv, aspect, 34.0, 0.94, u_time, 11.2, px);
        float s2 = star_layer(uv, aspect, 72.0, 0.968, u_time * 1.3, 4.7, px);
        col += vec3(0.88, 0.92, 1.0) * (s1 * 0.85 + s2 * 0.50) * star_vis * smoothstep(0.56, 0.04, uv.y);
    }

    // Crisp sun / moon disc (1.2 px anti-aliased edge) gently dips lower on lock.
    vec2 sun_pos = vec2(0.70, mix(0.31, 0.42, m) - ub * 0.035);
    vec2 sd = vec2((uv.x - sun_pos.x) * aspect, uv.y - sun_pos.y);
    float sdist = length(sd);
    float srad = mix(0.056, 0.042, m);
    float disc = 1.0 - smoothstep(srad - px * 1.2, srad + px * 1.2, sdist);
    float glow = exp(-dot(sd, sd) * mix(22.0, 36.0, m));
    col += sun * (glow * mix(0.45, 0.24, dark_mix) * (1.0 - 0.35 * m + 0.40 * ub)
                + disc * mix(0.82, 0.58, dark_mix) * (1.0 - 0.28 * m));

    float wind = (1.0 - 0.88 * m) * (1.0 + 0.55 * ub);
    float aa = max(px * 1.1, 0.0008);
    float crest_w = max(px * 1.5, 0.0011);

    // 5 layered wind-sculpted desert dunes with crisp crests and fine sand ripples.
    for (int i = 0; i < 5; i++) {
        float fi = float(i);
        float base = i == 0 ? 0.49 : i == 1 ? 0.57 : i == 2 ? 0.66 : i == 3 ? 0.76 : 0.87;
        float amp = i == 0 ? 0.042 : i == 1 ? 0.062 : i == 2 ? 0.072 : i == 3 ? 0.080 : 0.086;
        float freq = i == 0 ? 3.1 : i == 1 ? 4.3 : i == 2 ? 2.7 : i == 3 ? 3.7 : 2.3;
        float speed = i == 0 ? 0.018 : i == 1 ? -0.024 : i == 2 ? 0.030 : i == 3 ? -0.036 : 0.044;

        vec3 cd = i == 0 ? vec3(0.28, 0.19, 0.40) : i == 1 ? vec3(0.22, 0.14, 0.34)
                : i == 2 ? vec3(0.16, 0.10, 0.26) : i == 3 ? vec3(0.10, 0.065, 0.19) : vec3(0.055, 0.038, 0.115);
        vec3 cl = i == 0 ? vec3(0.93, 0.66, 0.58) : i == 1 ? vec3(0.88, 0.54, 0.48)
                : i == 2 ? vec3(0.78, 0.42, 0.40) : i == 3 ? vec3(0.62, 0.31, 0.35) : vec3(0.43, 0.20, 0.27);
        vec3 cn = i == 0 ? vec3(0.11, 0.09, 0.20) : i == 1 ? vec3(0.085, 0.07, 0.165)
                : i == 2 ? vec3(0.062, 0.050, 0.128) : i == 3 ? vec3(0.042, 0.035, 0.092) : vec3(0.025, 0.022, 0.060);

        float x = uv.x * freq + t * speed * (0.25 + 0.75 * wind) + fi * 1.7;
        float ridge = base + amp * (sin(x) * 0.68 + sin(x * 2.25 + 1.3) * 0.26 + sin(x * 4.8 - 0.6) * 0.06);
        float slope = cos(x) * 0.68 + cos(x * 2.25 + 1.3) * 0.58;

        float dy = uv.y - ridge;
        float cover = smoothstep(-aa, aa, dy);

        // Windward vs leeward slip-face contrast + silky fine 1:1 wind-blown sand ripples.
        float lit_side = smoothstep(-0.6, 0.8, slope);
        float rip_freq = 48.0 + fi * 16.0;
        float ripple = sin((uv.y - ridge) * rip_freq * 6.283 + sin(x_asp * 4.5 + fi) * 2.2 - t * 0.35 * wind)
                     * exp(-max(dy, 0.0) * 9.0);
        float fine_grain = (noise(vec2(x_asp * 340.0, uv.y * 460.0 + fi * 13.0)) - 0.5) * 0.016;

        vec3 sand_base = mix(mix(cl, cd, u_dark), cn, m);
        vec3 sand = sand_base * (0.78 + 0.30 * lit_side + ripple * 0.042 * (1.0 - 0.4 * m)) + vec3(fine_grain * (1.0 - 0.5 * m));

        // Razor-sharp 1.5 px sunlit/moonlit sand crest rim + soft slope highlight.
        float rim_px = exp(-(dy * dy) / (crest_w * crest_w)) * (0.28 + 0.36 * lit_side);
        float slope_glow = exp(-max(dy, 0.0) * 48.0) * (0.14 + 0.12 * lit_side);
        vec3 rim_col = mix(sun, vec3(1.0, 0.86, 0.64), ub * 0.6);
        sand += rim_col * (rim_px * (1.0 + 0.65 * ub) * (1.0 - 0.35 * m) + slope_glow * (1.0 - 0.45 * m));

        col = mix(col, sand, cover);
    }

    // Fine golden sand-dust sparkles carried by the wind (settle down completely on lock).
    if (wind > 0.08) {
        float dust = star_layer(vec2(uv.x - t * 0.018 * wind, uv.y + sin(uv.x * 6.0 + t * 0.4) * 0.01), aspect, 48.0, 0.968, u_time * 1.4, 15.1, px);
        col += mix(vec3(1.0, 0.88, 0.68), vec3(0.85, 0.82, 1.0), u_dark) * dust * 0.55 * wind * smoothstep(0.35, 0.78, uv.y);
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
