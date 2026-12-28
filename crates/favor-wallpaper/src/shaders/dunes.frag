// Dunes: sweeping desert ridges with razor-sharp 1.1 px wind-carved crests, fine sand ripple
// micro-striations, crisp 1.5 px sunlit rims, drifting dust sparkles and clear celestial disc,
// harmoniously tinted by u_accent.
// Lock: the desert wind calms, sand deepens into cool twilight, and stars emerge.
// Unlock: a warm luminous desert breeze sweeps across the crests with dust shimmer.
vec2 dune(int i) { // base height, wave height
    return i == 0 ? vec2(0.49, 0.042) : i == 1 ? vec2(0.57, 0.062) : i == 2 ? vec2(0.66, 0.072)
         : i == 3 ? vec2(0.76, 0.080) : vec2(0.87, 0.086);
}
vec4 line_at(float fi) {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    float ux = (v_coords.x - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float wind = (1.0 - 0.88 * m) * (1.0 + 0.55 * ub);
    int i = int(fi + 0.5);
    vec2 shape = dune(i);
    float freq = i == 0 ? 3.1 : i == 1 ? 4.3 : i == 2 ? 2.7 : i == 3 ? 3.7 : 2.3;
    float speed = i == 0 ? 0.018 : i == 1 ? -0.024 : i == 2 ? 0.030 : i == 3 ? -0.036 : 0.044;
    // The bass speeds the dunes along (the near ones more), without jumps.
    float x = ux * freq + (t * (0.25 + 0.75 * wind) + u_bass_time * (10.0 + 3.5 * fi)) * speed + fi * 1.7;
    float ridge = shape.x + shape.y * (sin(x) * 0.68 + sin(x * 2.25 + 1.3) * 0.26 + sin(x * 4.8 - 0.6) * 0.06);
    float slope = cos(x) * 0.68 + cos(x * 2.25 + 1.3) * 0.58;
    return vec4(fine(ridge), smoothstep(-0.6, 0.8, slope), sin(ux * aspect * 4.5 + fi) * 2.2);
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();

    // Lock cools & darkens both themes into tranquil desert nightfall.
    float dark_mix = clamp(u_dark + m * 0.90 * (1.0 - u_dark), 0.0, 1.0);
    vec3 sky_top_base = mix(
        mix(vec3(0.48, 0.65, 0.92), mix(vec3(0.55, 0.68, 0.88), a_d, 0.45), 0.55),
        accent_deep(vec3(0.025, 0.035, 0.105), 0.52),
        u_dark
    );
    vec3 sky_low_base = mix(
        mix(vec3(0.99, 0.80, 0.66), mix(vec3(0.98, 0.88, 0.82), a_d, 0.34), 0.48),
        mix(vec3(0.18, 0.12, 0.28), a_d * 0.44, 0.56),
        u_dark
    );
    vec3 sky_top = mix(sky_top_base, accent_deep(vec3(0.012, 0.018, 0.062), 0.46), m);
    vec3 sky_low = mix(sky_low_base, accent_deep(vec3(0.080, 0.066, 0.155), 0.54), m);
    vec3 sun_day = mix(mix(vec3(1.0, 0.94, 0.80), a_d, 0.18), mix(vec3(0.88, 0.86, 1.0), a_d, 0.48), u_dark);
    vec3 sun = mix(sun_day, mix(vec3(0.74, 0.82, 0.98), a_d, 0.35), m);

    float st = clamp(uv.y * (1.0 / 0.56), 0.0, 1.0);
    vec3 col = mix(sky_top, sky_low, st * st);

    // Crisp desert starfield emerging in the night sky (upper sky only).
    float star_vis = clamp(u_dark * 0.55 + m * 0.95, 0.0, 1.0) * (1.0 - 0.30 * ub);
    if (star_vis > 0.05 && uv.y < 0.56) {
        float s1 = star_layer(uv, aspect, 34.0, 0.94, u_time, 11.2, px);
        float s2 = star_layer(uv, aspect, 72.0, 0.968, u_time * 1.3, 4.7, px);
        col += mix(vec3(0.90, 0.93, 1.0), a_d, 0.20) * (s1 * 0.85 + s2 * 0.50) * star_vis * smoothstep(0.56, 0.04, uv.y);
    }

    // Crisp sun / moon disc (1.2 px anti-aliased edge) gently dips lower on lock.
    // Music: the sun bobs up and grows with the bass, its glow follows the level.
    float al = audio_level();
    float calm_m = 1.0 - m;
    // Only the sun bobs: the moon (dark theme or lock) stays put.
    float bob = calm_m * (1.0 - u_dark);
    vec2 sun_pos = vec2(0.70, mix(0.31, 0.42, m) - ub * 0.035 - 0.07 * ab * bob);
    vec2 sd = vec2((uv.x - sun_pos.x) * aspect, uv.y - sun_pos.y);
    float sd2 = dot(sd, sd);
    float sdist = sqrt(sd2);
    float srad = mix(0.056, 0.042, m) * (1.0 + 0.30 * ab * bob);
    float disc = 1.0 - smoothstep(srad - px * 1.2, srad + px * 1.2, sdist);
    float glow = fast_exp_neg(sd2 * mix(22.0, 36.0, m) / (1.0 + 1.2 * al * calm_m));
    col += sun * (glow * mix(0.45, 0.24, dark_mix) * (1.0 - 0.35 * m + 0.40 * ub + 1.2 * al * calm_m)
                + disc * mix(0.82, 0.58, dark_mix) * (1.0 - 0.28 * m));

    float wind = (1.0 - 0.88 * m) * (1.0 + 0.55 * ub);

    // 5 layered wind-sculpted desert dunes (coarse y-guard outside, branchless loop inside).
    if (uv.y > 0.43) {
        float aa = max(px * 1.1, 0.0008);
        float crest_w = max(px * 1.5, 0.0011);
        float inv_crest2 = 1.0 / (crest_w * crest_w);
        vec3 rim_col = mix(sun, mix(vec3(1.0, 0.88, 0.68), a_d, 0.35), ub * 0.6);

        vec3 cd_far = mix(vec3(0.26, 0.18, 0.36), mix(a_d, b_d, 0.45) * 0.44, 0.55);
        vec3 cd_near = accent_deep(vec3(0.050, 0.036, 0.110), 0.46);
        vec3 cl_far = mix(vec3(0.92, 0.68, 0.60), mix(vec3(0.92, 0.80, 0.76), a_d, 0.42), 0.58);
        vec3 cl_near = mix(vec3(0.44, 0.23, 0.30), accent_for_light(mix(a_d, b_d, 0.5)) * 0.68, 0.52);
        vec3 cn_far = mix(vec3(0.10, 0.085, 0.19), a_d * 0.22, 0.44);
        vec3 cn_near = accent_deep(vec3(0.022, 0.020, 0.055), 0.42);
        float rim_m = (1.0 + 0.65 * ub + 0.9 * al) * (1.0 - 0.35 * m);
        float glow_m = 1.0 - 0.45 * m;

        // The dune that covers this pixel hides everything behind it: start there.
        float first = 0.0;
        for (int i = 1; i < 5; i++) {
            vec4 line = line_of(float(i));
            if (uv.y - (line.x + line.y) >= aa) first = float(i);
        }
        for (int i = 0; i < 5; i++) {
            float fi = float(i);
            if (fi < first) continue;
            float k = fi * 0.25;
            vec2 shape = dune(i);
            if (uv.y < shape.x - shape.y - 0.01) continue;
            vec4 line = line_of(fi);
            float ridge = line.x + line.y;
            float dy = uv.y - ridge;
            float cover = smoothstep(-aa, aa, dy);
            float lit_side = line.z;

            float dy_pos = max(dy, 0.0);
            float rip_freq = 48.0 + fi * 16.0;
            float ripple = sin(dy_pos * rip_freq * 6.283 + line.w - t * 0.35 * wind)
                         * exp(-dy_pos * 9.0);

            vec3 cd = mix(cd_far, cd_near, k);
            vec3 cl = mix(cl_far, cl_near, k);
            vec3 cn = mix(cn_far, cn_near, k);
            vec3 sand_base = mix(mix(cl, cd, u_dark), cn, m);
            vec3 sand = sand_base * (0.78 + 0.30 * lit_side + ripple * 0.042 * (1.0 - 0.4 * m));

            float rim_px = exp(-(dy * dy) * inv_crest2) * (0.28 + 0.36 * lit_side);
            float slope_glow = exp(-dy_pos * 48.0) * (0.14 + 0.12 * lit_side);
            sand += rim_col * (rim_px * rim_m + slope_glow * glow_m);

            col = mix(col, sand, cover);
            wall_grain = max(wall_grain, cover * (1.0 - 0.5 * m)); // sand
        }
    }

    // Fine sand-dust sparkles carried by the wind (only in lower half, settle down on lock).
    if (wind > 0.08 && uv.y > 0.35) {
        float dust = star_layer(vec2(uv.x - t * 0.018 * wind, uv.y + sin(uv.x * 6.0 + t * 0.4) * 0.01), aspect, 48.0, 0.968, u_time * 1.4, 15.1, px);
        col += mix(vec3(1.0, 0.90, 0.74), mix(vec3(0.90, 0.92, 1.0), a_d, 0.40), u_dark)
             * dust * (0.55 + 1.6 * ah) * wind * smoothstep(0.35, 0.78, uv.y);
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
