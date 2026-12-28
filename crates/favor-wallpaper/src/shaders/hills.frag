// Hills: multi-octave rolling mountain/hill silhouettes with crisp 1.2 px ridge edges, sharp 1.5 px
// sunlit/moonlit rim lighting, valley mist layers and pinpoint starfield, tinted by u_accent.
// Lock: dusk falls into starry night — the sun sets behind the far ridge, stars emerge, silver
// moonlight rims the hills.
// Unlock: crisp golden dawn breath rises swiftly over the hills, dissolving the stars into day/twilight.
vec4 line_at(float fi) {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.05 + u_phase * 2.0;
    float x = ((v_coords.x - 0.5) * (1.0 - 0.018 * ub) + 0.5) * aspect;
    float k = fi * 0.2;
    // The bass speeds the hills along, the near ones more (parallax), without jumps.
    float drift = (t * (0.25 + k * 0.18) + u_bass_time * (0.5 + 2.2 * k)) * (1.0 - 0.65 * m);
    float h = 0.43 + k * 0.095
            + 0.058 * sin(x * (0.95 + k * 0.65) + fi * 2.3 + drift)
            + 0.022 * sin(x * (2.5 + k * 1.1) - fi * 1.4 + drift * 1.2)
            + 0.007 * sin(x * (7.2 + k * 3.0) + fi * 4.1);
    return vec4(fine(h), 0.0, 1.0);
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time * 0.05 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();

    float night = clamp(m * 0.92 + u_dark * 0.35, 0.0, 1.0);
    vec3 sky_top_day = mix(
        mix(vec3(0.46, 0.67, 0.94), mix(vec3(0.55, 0.68, 0.88), a_d, 0.42), 0.60),
        accent_deep(vec3(0.04, 0.07, 0.19), 0.55),
        u_dark
    );
    vec3 sky_bot_day = mix(
        mix(vec3(0.99, 0.85, 0.74), mix(vec3(0.97, 0.90, 0.86), a_d, 0.32), 0.50),
        mix(vec3(0.28, 0.18, 0.34), a_d * 0.52, 0.55),
        u_dark
    );
    vec3 sky_top = mix(sky_top_day, accent_deep(vec3(0.015, 0.024, 0.080), 0.48), m);
    vec3 sky_bot = mix(sky_bot_day, accent_deep(vec3(0.075, 0.085, 0.210), 0.55), m);
    vec3 col = mix(sky_top, sky_bot, smoothstep(0.0, 0.62, uv.y));

    float lx = 0.32 + 0.20 * sin(t * 0.45);
    float al = audio_level();
    // The sun bobs up with the bass and swells with the music level.
    float ly = mix(0.38, 0.68, m) - ub * 0.08 - 0.07 * ab * (1.0 - m);
    vec2 svec = vec2((uv.x - lx) * aspect, uv.y - ly);
    float sdist = length(svec);
    vec3 sun_col = mix(mix(vec3(1.0, 0.90, 0.72), a_d, 0.22), mix(vec3(0.92, 0.84, 1.0), a_d, 0.55), u_dark);
    sun_col = mix(sun_col, mix(vec3(0.98, 0.56, 0.40), b_d, 0.28), smoothstep(0.15, 0.70, m));
    float sun_vis = (1.0 - smoothstep(0.55, 0.96, m)) * (1.0 + 0.55 * ub);
    float sun_r = 0.032 * (1.0 + 0.30 * ab * (1.0 - m));
    float sun_disc = 1.0 - smoothstep(sun_r - px * 1.2, sun_r + px * 1.2, sdist);
    col += sun_col * (fast_exp_neg(sdist * (3.4 - 1.3 * al)) * (0.40 + 0.55 * al) + sun_disc * 0.55) * sun_vis;

    if (ub > 0.001) {
        float dy_d = (uv.y - 0.46) * (1.0 / 0.14);
        float dx_d = (uv.x - lx) * 1.4;
        col += mix(vec3(1.0, 0.80, 0.58), a_d, 0.30) * fast_exp_neg(dy_d * dy_d + dx_d * dx_d) * ub * 0.35;
    }

    float star_vis = clamp(u_dark * 0.45 + m * 0.95 + 0.40 * ah * u_dark, 0.0, 1.0) * (1.0 - 0.35 * ub);
    if (star_vis > 0.05 && uv.y < 0.58) {
        float s1 = star_layer(uv, aspect, 32.0, 0.935 - 0.02 * ah, u_time, 2.3, px);
        float s2 = star_layer(uv, aspect, 68.0, 0.965, u_time * 1.2, 7.1, px);
        col += mix(vec3(0.88, 0.94, 1.0), a_d, 0.20) * (s1 * 0.90 + s2 * 0.55) * star_vis * smoothstep(0.58, 0.04, uv.y);

        if (m > 0.12 && uv.y < 0.35 && uv.x > 0.58) {
            vec2 mpos = vec2(0.76 * aspect, mix(0.08, 0.18, m));
            vec2 mp = vec2(x, uv.y) - mpos;
            float md = length(mp);
            float mr = 0.026;
            float disc = 1.0 - smoothstep(mr - px * 1.2, mr + px * 1.2, md);
            float cut = 1.0 - smoothstep(mr * 0.92 - px * 1.2, mr * 0.92 + px * 1.2, length(mp - vec2(0.011, -0.005)));
            float crescent = clamp(disc - cut, 0.0, 1.0);
            float m_glow = fast_exp_neg(md * 14.0) * 0.18;
            col += mix(vec3(0.86, 0.92, 1.0), a_d, 0.22) * (crescent * 0.85 + m_glow) * smoothstep(0.12, 0.85, m);
        }
    }

    // Coarse cull above the first hill's mist (it fades out completely 0.18 above the ridge;
    // ridges reach 0.087 above their base), so the cut never shows as a horizontal line.
    if (uv.y > 0.15) {
        float aa = max(px * 1.15, 0.0008);
        float rim_w = max(px * 1.6, 0.0011);
        float inv_rim2 = 1.0 / (rim_w * rim_w);
        vec3 rim_col = mix(sun_col, mix(vec3(0.76, 0.88, 1.0), a_d, 0.45), m);
        vec3 mist_col = mix(sky_bot, mix(vec3(0.75, 0.85, 1.0), a_d, 0.35), night * 0.5);

        vec3 far_c = mix(
            mix(mix(vec3(0.64, 0.74, 0.84), mix(vec3(0.65, 0.74, 0.82), a_d, 0.38), 0.65),
                mix(vec3(0.22, 0.17, 0.34), a_d * 0.44, 0.52), u_dark),
            mix(vec3(0.10, 0.12, 0.24), a_d * 0.24, 0.45), m);
        vec3 near_c = mix(
            mix(mix(vec3(0.24, 0.42, 0.38), accent_for_light(a_d) * 0.68, 0.55),
                accent_deep(vec3(0.055, 0.055, 0.14), 0.48), u_dark),
            accent_deep(vec3(0.022, 0.028, 0.075), 0.42), m);

        float mist_fade = (1.0 - 0.45 * m) * (1.0 + 0.9 * am);
        float slope_fade = 1.0 - 0.5 * m;
        float rim_gain = (1.0 + 0.55 * ub + 0.9 * al) * (1.0 - 0.25 * m);

        // The hill that covers this pixel hides everything behind it: start there.
        float first = 0.0;
        for (int i = 1; i < 6; i++) {
            vec4 line = line_of(float(i));
            if (uv.y - (line.x + line.y) >= aa) first = float(i);
        }
        // 6-hill stack with scanline-coherent vertical early-out (8x8 quad spans only 0.0067 in y).
        for (int i = 0; i < 6; i++) {
            float fi = float(i);
            if (fi < first) continue;
            float k = fi * 0.2;
            float base_y = 0.43 + k * 0.095;
            if (uv.y < base_y - 0.27) continue;
            vec4 line = line_of(fi);
            float h = line.x + line.y;

            float dy = uv.y - h;
            if (dy < -0.18) continue;
            float cover = smoothstep(-aa, aa, dy);
            if (cover < 0.999) {
                float mist = (1.0 - cover) * exp(-max(-dy, 0.0) * 16.0) * (0.16 - 0.09 * k) * mist_fade
                           * smoothstep(0.18, 0.12, -dy);
                col += mist_col * mist;
            }
            if (cover > 0.001) {
                vec3 hill = mix(far_c, near_c, k);
                float rim_px = abs(dy) < rim_w * 4.5 ? exp(-(dy * dy) * inv_rim2) : 0.0;
                float slope_lit = dy < 0.25 ? exp(-max(dy, 0.0) * 20.0) * (0.22 - 0.12 * k) : 0.0;
                vec3 shaded = hill * (0.86 + 0.22 * (1.0 - smoothstep(0.0, 0.35, dy)))
                            + rim_col * (slope_lit * slope_fade + rim_px * (0.36 - 0.18 * k) * rim_gain);
                col = mix(col, shaded, cover);
            }
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
