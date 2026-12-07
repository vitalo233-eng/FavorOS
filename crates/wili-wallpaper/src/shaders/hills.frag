// Hills: multi-octave rolling mountain/hill silhouettes with crisp 1.2 px ridge edges, sharp 1.5 px
// sunlit/moonlit rim lighting, valley mist layers and pinpoint starfield.
// Lock: dusk falls into starry night — the sun sets behind the far ridge, stars emerge, silver
// moonlight rims the hills.
// Unlock: crisp golden dawn breath rises swiftly over the hills, dissolving the stars into day/twilight.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.05 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    // Nightfall progression: lock pushes both dark and light themes smoothly into deep starry night.
    float night = clamp(m * 0.92 + u_dark * 0.35, 0.0, 1.0);
    vec3 sky_top_day = mix(vec3(0.46, 0.67, 0.94), vec3(0.05, 0.08, 0.22), u_dark);
    vec3 sky_bot_day = mix(vec3(0.99, 0.84, 0.72), vec3(0.38, 0.22, 0.42), u_dark);
    vec3 sky_top_night = vec3(0.015, 0.025, 0.085);
    vec3 sky_bot_night = vec3(0.08, 0.09, 0.22);

    vec3 sky_top = mix(sky_top_day, sky_top_night, m);
    vec3 sky_bot = mix(sky_bot_day, sky_bot_night, m);
    vec3 col = mix(sky_top, sky_bot, smoothstep(0.0, 0.62, uv.y));

    // Sun sets below the distant ridge on lock; dawn blush rises on unlock breath.
    float lx = 0.32 + 0.20 * sin(t * 0.45);
    float ly = mix(0.38, 0.68, m) - ub * 0.08;
    vec2 svec = vec2((uv.x - lx) * aspect, uv.y - ly);
    float sdist = length(svec);
    vec3 sun_col = mix(vec3(1.0, 0.88, 0.68), vec3(0.88, 0.66, 0.96), u_dark);
    sun_col = mix(sun_col, vec3(0.98, 0.52, 0.36), smoothstep(0.15, 0.70, m));
    float sun_vis = (1.0 - smoothstep(0.55, 0.96, m)) * (1.0 + 0.55 * ub);
    float sun_disc = 1.0 - smoothstep(0.032 - px * 1.2, 0.032 + px * 1.2, sdist);
    col += sun_col * (exp(-sdist * 3.4) * 0.40 + sun_disc * 0.55) * sun_vis;

    // Unlock dawn horizon blush.
    if (ub > 0.001) {
        float dawn = exp(-pow((uv.y - 0.46) / 0.14, 2.0)) * exp(-pow((uv.x - lx) * 1.4, 2.0));
        col += vec3(1.0, 0.78, 0.56) * dawn * ub * 0.35;
    }

    // Crisp pinpoint starfield & slender crescent moon emerge as night falls.
    float star_vis = clamp(u_dark * 0.45 + m * 0.95, 0.0, 1.0) * (1.0 - 0.35 * ub);
    if (star_vis > 0.05) {
        float s1 = star_layer(uv, aspect, 32.0, 0.935, u_time, 2.3, px);
        float s2 = star_layer(uv, aspect, 68.0, 0.965, u_time * 1.2, 7.1, px);
        col += vec3(0.86, 0.93, 1.0) * (s1 * 0.90 + s2 * 0.55) * star_vis * smoothstep(0.58, 0.04, uv.y);

        // Crescent moon rising softly in upper-right on lock screen.
        if (m > 0.12) {
            vec2 mpos = vec2(0.76 * aspect, mix(0.08, 0.18, m));
            vec2 mp = vec2(x, uv.y) - mpos;
            float md = length(mp);
            float mr = 0.026;
            float disc = 1.0 - smoothstep(mr - px * 1.2, mr + px * 1.2, md);
            float cut = 1.0 - smoothstep(mr * 0.92 - px * 1.2, mr * 0.92 + px * 1.2, length(mp - vec2(0.011, -0.005)));
            float crescent = clamp(disc - cut, 0.0, 1.0);
            float m_glow = exp(-md * 14.0) * 0.18;
            col += vec3(0.84, 0.91, 1.0) * (crescent * 0.85 + m_glow) * smoothstep(0.12, 0.85, m);
        }
    }

    float aa = max(px * 1.15, 0.0008);
    float rim_w = max(px * 1.6, 0.0011);

    // 6 layered rolling hills with crisp multi-octave contours, sharp edges, and valley mist.
    for (int i = 0; i < 6; i++) {
        float fi = float(i);
        float k = fi / 5.0;
        float drift = t * (0.25 + k * 0.18) * (1.0 - 0.65 * m);
        float h = 0.43 + k * 0.095
                + 0.058 * sin(x * (0.95 + k * 0.65) + fi * 2.3 + drift)
                + 0.022 * sin(x * (2.5 + k * 1.1) - fi * 1.4 + drift * 1.2)
                + 0.007 * sin(x * (7.2 + k * 3.0) + fi * 4.1)
                + 0.0025 * (noise(vec2(x * (18.0 + k * 10.0), fi * 3.7)) - 0.5);

        vec3 near_d = vec3(0.07, 0.06, 0.16);
        vec3 far_d = vec3(0.26, 0.18, 0.38);
        vec3 near_l = vec3(0.24, 0.46, 0.36);
        vec3 far_l = vec3(0.64, 0.74, 0.84);
        vec3 hill_day = mix(mix(far_l, near_l, k), mix(far_d, near_d, k), u_dark);
        vec3 hill_night = mix(vec3(0.11, 0.13, 0.25), vec3(0.025, 0.032, 0.085), k);
        vec3 hill = mix(hill_day, hill_night, m);

        float dy = uv.y - h;
        float cover = smoothstep(-aa, aa, dy);
        // Valley mist gathering in the hollow right above each ridge.
        float mist = (1.0 - cover) * exp(-max(-dy, 0.0) * 16.0) * (0.16 - 0.09 * k) * (1.0 - 0.45 * m);
        col += mix(sky_bot, vec3(0.75, 0.85, 1.0), night * 0.5) * mist;

        // Crisp 1.6 px rim light + soft top slope scatter.
        float rim_px = exp(-(dy * dy) / (rim_w * rim_w));
        float slope_lit = exp(-max(dy, 0.0) * 20.0) * (0.22 - 0.12 * k);
        vec3 rim_col = mix(sun_col, vec3(0.68, 0.82, 1.0), m);
        float rim_amp = (0.36 - 0.18 * k) * (1.0 + 0.55 * ub) * (1.0 - 0.25 * m);
        vec3 shaded = hill * (0.86 + 0.22 * (1.0 - smoothstep(0.0, 0.35, dy)))
                    + rim_col * (slope_lit * (1.0 - 0.5 * m) + rim_px * rim_amp);
        col = mix(col, shaded, cover);
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
