// Aurora: crisp northern-lights curtains with fine vertical striations, 1-2 px luminous lower rims,
// multi-layer pinpoint stars and O(1) cell-grid bokeh fireflies, tinted harmoniously by u_accent.
// Lock: curtains descend and dim out, leaving a serene low glow below the clock and crisp night stars.
// Unlock: an upward shimmering inhale sweeps fresh curtains back across the sky.
float firefly_grid(vec2 uv, float aspect, float density, float thresh, float t, float seed, float px, float m, float ub) {
    vec2 flow = vec2(uv.x, fract(uv.y + t * (0.015 + seed * 0.004) * (1.0 - 0.75 * m) + ub * 0.04));
    vec2 g = vec2(flow.x * aspect * density, flow.y * density);
    vec2 id = floor(g);
    float h = hash12(id + vec2(seed * 7.3, 13.1));
    if (h < thresh) return 0.0;
    vec2 f = fract(g);
    vec2 rnd = hash22(id + vec2(seed * 2.1, 5.7));
    vec2 pos = vec2(0.32, 0.32) + rnd * 0.36 + 0.04 * vec2(sin(t * 0.7 + h * 19.0), cos(t * 0.6 + h * 23.0));
    vec2 cell_d = f - pos;
    float cell_win = smoothstep(0.28, 0.05, length(cell_d));
    if (cell_win <= 0.001) return 0.0;
    vec2 dp = cell_d / density;
    float d2 = dot(dp, dp);
    float halo_r = 0.007 + 0.011 * fract(h * 17.3);
    float core_r = px * (1.2 + 1.0 * fract(h * 31.7));
    float tw = 0.5 + 0.5 * sin(u_time * (0.8 + fract(h * 11.3) * 1.6) + h * 62.83);
    float core = exp(-d2 / (core_r * core_r)) * 0.68;
    float halo = fast_exp_neg(sqrt(d2) / halo_r) * 0.14 * cell_win;
    float lock_band = mix(1.0, smoothstep(0.32, 0.55, uv.y), m);
    return (core + halo) * tw * lock_band;
}

vec3 curtain(int i) { // wave frequency, amplitude, phase
    return i == 0 ? vec3(1.45, 0.095, 0.0) : (i == 1 ? vec3(2.05, 0.062, 2.2) : vec3(1.15, 0.115, 4.1));
}
vec4 line_at(float fi) {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float u = (v_coords.x - 0.5) * (1.0 - 0.022 * ub) + 0.5;
    float x = u * aspect;
    float sin_u_pi = sin(u * 3.14159);
    int i = int(fi + 0.5);
    vec3 cur = curtain(i);
    float rph = cur.z;
    float y0 = i == 0 ? 0.56 : (i == 1 ? 0.67 : 0.46);
    float tm = i == 0 ? 1.00 : (i == 1 ? 0.82 : 1.20);
    float rt = (u_time * 0.24 + u_phase) * tm;
    float n_base = 0.5 + 0.28 * sin(x * 1.75 + rt * 0.20 + rph * 1.3)
                       + 0.16 * sin(x * 3.85 - rt * 0.14 + rph * 2.7);
    float descend = m * (0.28 + 0.06 * fi);
    float lift = ub * (0.048 - 0.01 * fi) * sin_u_pi;
    // Each curtain jumps with its own part of the music: the lowest with the bass, the
    // middle one with the mids, the top one with the highs. Highest in the middle of the
    // screen, so the line arches up rather than sliding.
    float band = i == 2 ? audio_bass() : (i == 0 ? audio_mid() : audio_high());
    float jump_k = i == 2 ? 0.11 : (i == 0 ? 0.085 : 0.07);
    lift += band * jump_k * (0.55 + 0.45 * sin_u_pi);
    float wave = cur.y * (1.0 - 0.45 * m) * (1.0 + 0.35 * band) * sin(x * cur.x + rt + rph)
               + 0.022 * sin(x * (cur.x * 2.8) - rt * 1.4 + rph * 1.7)
               + 0.065 * (n_base - 0.5) * (1.0 - 0.4 * m);
    float flow = 0.48 + 0.52 * sin(x * 2.4 - rt * 1.5 + rph * 2.7);
    return vec4(fine(y0 + wave + descend - lift), flow, sin(x * 4.5 + rt * 0.9) * 1.8);
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float al = audio_level();
    float t = u_time * 0.24 + u_phase;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.022 * ub) + 0.5;
    float u = uv.x;
    float v = uv.y;
    float x = u * aspect;

    // Accent-harmonized aurora triad: primary (accent), secondary (+42 deg), lower-rim (-36 deg).
    vec3 a_dark = accent_hi();
    vec3 b_dark = accent_pos();
    vec3 e_dark = accent_neg();
    vec3 deep_dark = accent_deep(vec3(0.028, 0.048, 0.140), 0.52);

    vec3 a_light = accent_for_light(a_dark);
    vec3 b_light = accent_for_light(b_dark);
    vec3 e_light = accent_for_light(e_dark);
    vec3 deep_light = accent_light_bg(vec3(0.84, 0.90, 0.98), 0.72);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 c_deep = mix(deep_light, deep_dark, dark_mix);
    vec3 c_a = mix(a_light, a_dark, dark_mix);
    vec3 c_b = mix(b_light, b_dark, dark_mix);
    vec3 c_e = mix(e_light, e_dark, dark_mix);

    // Deep night-to-horizon sky gradient + soft nebula mist (1 noise + smooth swell).
    vec3 col = mix(c_deep * 0.62, c_deep * 1.42, smoothstep(0.0, 1.0, v));
    float neb = noise(vec2(x * 1.35 + t * 0.05, v * 1.45 - t * 0.03)) * 0.72
              + (0.5 + 0.5 * sin(x * 2.4 - v * 2.1 + t * 0.12)) * 0.28;
    float neb_gain = (0.18 + 0.10 * u_energy) * (1.0 - 0.55 * m) * (1.0 + 0.25 * ub + 0.30 * am);
    col += mix(c_a, c_b, neb) * (neb * neb * 0.90) * neb_gain;

    // Crisp 1-2 px pinpoint starfield (visible in upper sky, brightens gently on lock screen).
    if (dark_mix > 0.05 && v < 0.92) {
        float s1 = star_layer(uv, aspect, 28.0, 0.94, u_time, 1.7, px);
        float s2 = star_layer(uv, aspect, 62.0, 0.965, u_time * 1.3, 5.3, px);
        float sky_mask = smoothstep(0.92, 0.12, v);
        float star_vis = dark_mix * sky_mask * (0.65 + 0.45 * m + 0.20 * ub + 0.24 * ah);
        vec3 star_tint = mix(vec3(0.86, 0.93, 1.0), mix(vec3(1.0), c_a, 0.25), hash12(floor(uv * 80.0)));
        col += star_tint * (s1 * 0.85 + s2 * 0.55) * star_vis;
    }

    // Three striated northern-lights curtains with crisp vertical filaments and sharp 1.6 px lower rim.
    float curtain_fade = (1.0 - 0.86 * m) * (1.0 + 0.38 * ub);
    // Play of light follows how loud the music is (its own level, not the system volume).
    float energy = 0.60 + 0.40 * u_energy + 0.55 * al;
    float rim_w = max(px * 1.65, 0.0011);
    float inv_rim2 = 1.0 / (rim_w * rim_w);
    float inv_core2 = inv_rim2 * (1.0 / 9.0);
    float is_light = step(dark_mix, 0.45);

    for (int i = 0; i < 3; i++) {
        float fi = float(i);
        float tm = i == 0 ? 1.00 : (i == 1 ? 0.82 : 1.20);
        float rt = t * tm;

        float band = i == 2 ? ab : (i == 0 ? am : ah);
        vec4 line = line_of(fi);
        float ry = line.x + line.y;

        float above = ry - v;
        float curtain_h = (0.22 - 0.03 * fi) * (1.0 - 0.55 * m) * (1.0 + 0.18 * ub + 0.30 * band + 0.25 * al);
        // Out of this curtain's reach (its light is far under a colour step there).
        if (above < -0.25 || above > curtain_h * 10.0) continue;
        float dist = abs(above);
        float dist2 = dist * dist;

        // Crisp high-frequency vertical aurora striations (analytic multi-harmonic, zero hash cost!).
        float ray_coord = x * (24.0 + 10.0 * fi) + line.w - rt * (1.6 + 0.5 * fi);
        float rays_a = 0.5 + 0.30 * sin(ray_coord + v * 2.1 + fi * 3.1)
                           + 0.20 * sin(ray_coord * 1.73 - v * 3.2 + rt * 0.5);
        float rays_b = 0.5 + 0.32 * sin(ray_coord * 2.7 + rays_a * 3.8 + v * 4.5 - rt * 0.6)
                           + 0.18 * sin(ray_coord * 4.9 - v * 2.8 + fi * 1.7);
        float fil_raw = clamp(rays_a * 0.62 + rays_b * 0.38, 0.0, 1.0);
        float filaments = fil_raw * fil_raw;
        float fine_threads = smoothstep(0.62, 0.94, rays_b) * (0.45 + 0.55 * rays_a);

        float sharp_rim = exp(-min(dist2 * inv_rim2, 18.0));
        float thin_core = fast_exp_neg(dist2 * inv_core2);
        float veil = smoothstep(-0.012, 0.006, above) * fast_exp_neg(max(above, 0.0) / max(curtain_h, 0.02));
        float lower_glow = fast_exp_neg(max(-above, 0.0) * 31.25) * 0.25;

        float flow = line.z;
        float weight = (sharp_rim * (0.78 + 0.65 * fine_threads)
                      + thin_core * (0.35 + 0.50 * filaments)
                      + veil * (0.24 + 0.72 * filaments + 0.42 * fine_threads)
                      + lower_glow * 0.45) * flow * energy * curtain_fade;

        vec3 r_low = i == 0 ? c_e : (i == 1 ? c_a : mix(c_a, c_e, 0.4));
        vec3 r_high = i == 0 ? c_a : c_b;
        vec3 r_col = mix(r_low, r_high, clamp(above / max(curtain_h, 0.05), 0.0, 1.0));
        r_col = mix(r_col, vec3(0.94, 0.98, 1.0), sharp_rim * 0.32 * (0.6 + 0.4 * ub));

        vec3 light_res = mix(col, mix(r_col, c_deep, 0.15), clamp(weight * 0.42, 0.0, 0.75));
        vec3 dark_res = col + r_col * weight * (i == 0 ? 0.74 : (i == 1 ? 0.56 : 0.44));
        col = mix(dark_res, light_res, is_light);
    }

    // Quiet, serene glow settling below the lock-screen clock (around y = 0.40..0.46) when locked.
    if (m > 0.005) {
        vec2 gpos = vec2((u - 0.5) * aspect * 0.72, (v - 0.44) * 2.4);
        float quiet_glow = fast_exp_neg(dot(gpos, gpos) * 2.5) * (0.85 + 0.15 * sin(t * 1.3 + x * 1.4));
        float uc = (u - 0.5) * 2.0;
        float wisp_y = 0.46 + 0.028 * uc * uc + 0.008 * sin(x * 2.2 + t * 0.7);
        float wisp_d = abs(v - wisp_y);
        float ue = (u - 0.5) * 3.1;
        float wisp_env = fast_exp_neg(ue * ue);
        float wr = max(px * 2.2, 0.0018);
        float wisp = (fast_exp_neg((wisp_d * wisp_d) * (1.0 / (0.018 * 0.018))) * 0.35
                    + exp(-min((wisp_d * wisp_d) / (wr * wr), 18.0)) * 0.14) * wisp_env;
        vec3 q_col = mix(c_a, c_b, 0.5 + 0.5 * sin(u * 2.8 + t * 0.5));
        col += q_col * (quiet_glow * 0.28 + wisp * 0.50) * m;
    }

    // O(1) cell-grid bokeh fireflies (replaces O(16) per-pixel loop).
    float f1 = firefly_grid(uv, aspect, 6.0, 0.80, t, 1.0, px, m, ub);
    float f2 = firefly_grid(uv, aspect, 9.0, 0.86, t * 1.25, 2.7, px, m, ub);
    float fly_gain = 1.0 - 0.42 * m + 0.45 * ub + 0.35 * ah;
    col += mix(c_a, vec3(1.0), 0.42) * f1 * fly_gain
         + mix(c_b, vec3(1.0), 0.48) * f2 * fly_gain;

    // Unlock gentle luminous breath wave sweeping upward.
    if (ub > 0.001) {
        float front = 0.92 - u_burst * 0.95;
        float wd = abs(v - front);
        float wr = max(px * 3.0, 0.002);
        float wave_rim = exp(-min((wd * wd) / (wr * wr), 18.0)) * 0.18 + fast_exp_neg(wd * 16.0) * 0.14;
        col += mix(c_e, c_a, u) * wave_rim * ub;
    }

    // Vignette + soft in-tone lock screen clock readability veil.
    vec2 vd = vec2((u - 0.5) * aspect * 0.88, (v - 0.5) * 1.08);
    float vig = sstep(1.30, 0.35, length(vd));
    col *= mix(mix(0.84, 0.58, dark_mix), 1.0, vig);
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
