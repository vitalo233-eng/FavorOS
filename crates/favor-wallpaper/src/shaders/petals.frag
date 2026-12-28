// Petals: curved translucent frosted-glass botanical blades fanning from the base with razor-sharp
// 1.3 px glass rim highlights, delicate 1 px longitudinal veins, and pinpoint light motes,
// tinted harmoniously by u_accent.
// Lock: petals close smoothly inward into a serene glowing glass bud centered below the clock.
// Unlock: the bud blooms open with a crisp inhale flare and crystalline specular glint along the veins.
// Row i: petal i's middle angle and half width.
vec4 line_at(float fi) {
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.045 + u_phase * 2.0;
    float fan_spread = mix(2.25, 0.46, m) * (1.0 + 0.10 * ub);
    // The bass speeds each petal's sway up, every petal by its own random amount.
    float bass_rate = 1.0 + 2.5 * hash12(vec2(fi * 17.31 + 3.7, 11.1));
    float sway = 0.05 * (1.0 - 0.72 * m) * sin(t * 2.8 + u_bass_time * bass_rate + fi * 1.15);
    float centre = -1.5708 + (fi * 0.125 - 0.5) * fan_spread + sway;
    float half_w = mix(0.165 + 0.038 * sin(fi * 1.3), 0.115 + 0.02 * sin(fi * 1.3), m);
    return vec4(fine(centre), fine(half_w));
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time * 0.045 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.020 * ub) + 0.5;

    vec2 c = vec2(0.5 * aspect, mix(1.22, 1.30, m));
    vec2 p = vec2(uv.x * aspect, uv.y) - c;
    float r = length(p);
    float a = atan(p.y, p.x);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();
    vec3 e_d = accent_neg();

    vec3 bg_top = mix(accent_light_bg(vec3(0.95, 0.93, 0.98), 0.72), accent_deep(vec3(0.020, 0.015, 0.068), 0.55), dark_mix);
    vec3 bg_bot = mix(accent_light_bg(vec3(0.98, 0.94, 0.96), 0.68), accent_deep(vec3(0.050, 0.026, 0.125), 0.62), dark_mix);
    vec3 col = mix(bg_top, bg_bot, smoothstep(0.0, 1.0, uv.y));

    if (dark_mix > 0.1 && uv.y < 0.85) {
        float st = star_layer(uv, aspect, 46.0, 0.962, u_time, 4.8, px);
        col += mix(vec3(0.94, 0.90, 1.0), a_d, 0.30) * st * 0.45 * dark_mix * smoothstep(0.85, 0.08, uv.y);
    }

    float al = audio_level();
    float max_reach = mix(1.78, 1.02, m) * (1.0 + 0.05 * ub);

    if (r > 0.21 && r < max_reach + 0.02) {
        float r_eff = max(r, 0.25);
        float tip_t = clamp((r - 0.24) / max(max_reach - 0.24, 0.1), 0.0, 1.0);
        float s_tip = max(sin(tip_t * 3.14159), 0.0);
        float lobe = mix(s_tip, sqrt(s_tip), 0.56);
        float prof_scale = mix(0.42 + 0.65 * lobe, 0.02 + 1.02 * lobe, m);
        float fade = smoothstep(0.22, 0.44, r) * (1.0 - smoothstep(max_reach - 0.02, max_reach + 0.01, r));

        float aa = max(px * 1.3, 0.0009);
        float rim_w = max(hair_px() * 1.5, 0.0011);
        float inv_rim2 = 1.0 / (rim_w * rim_w);
        float vein_w = max(hair_px(), 0.0008);
        float inv_vein2 = 1.0 / (vein_w * vein_w);

        float glint_r = mix(0.35, max_reach, clamp(u_burst * 1.25, 0.0, 1.0));
        float gr = (r - glint_r) * (1.0 / 0.14);
        float unlock_glint = ub * fast_exp_neg(gr * gr) * 0.55;
        // Bass beats send light along the veins from the base to the tips.
        float vein_run = 0.0;
        for (int j = 0; j < 4; j++) {
            float age = j == 0 ? u_beats.x : (j == 1 ? u_beats.y : (j == 2 ? u_beats.z : u_beats.w));
            if (age > 2.0) continue;
            float d = (tip_t - age * 1.4) / 0.10;
            vein_run += exp(-d * d) * exp(-age * 1.2);
        }
        vein_run *= audio_vis() * (1.0 - 0.7 * m);
        float global_ang = sin(t * 1.2) * 0.04 * (1.0 - m);
        float body_grad = 0.65 + 0.52 * (1.0 - tip_t);
        float glass_k = fade * mix(0.44, 0.38, m);
        float dark_add = smoothstep(0.35, 0.65, dark_mix) * fade * 0.14 * (1.0 - 0.3 * m + 0.35 * ub + 1.6 * al);
        float spec_fade = fade * (1.0 - 0.28 * m);
        float rim_k = 0.34 + 0.32 * ub + 0.75 * al;
        float vein_k = 0.28 + 0.36 * ub + 0.70 * al + 1.6 * vein_run;
        float curve_mag = mix(0.32, 0.12, m) * (r - 0.55);

        vec3 p_a = mix(mix(vec3(1.0), mix(e_d, a_d, 0.35), 0.68), mix(e_d, a_d, 0.35), dark_mix);
        vec3 p_b = mix(mix(vec3(1.0), b_d, 0.65), b_d, dark_mix);

        // Petals further from this pixel's angle than the widest one with its sway cannot reach it.
        float fan_spread = mix(2.25, 0.46, m) * (1.0 + 0.10 * ub);
        float reach = mix(0.203, 0.135, m) * prof_scale + 0.05 * (1.0 - 0.72 * m) + 0.01 + rim_w * 4.5 / r_eff;
        float fan_ang = a + global_ang + 1.5708;

        // 9-petal fan with coarse angular cull outside each petal's 1.5 px rim.
        for (int i = 0; i < 9; i++) {
            float fi = float(i);
            float k = fi * 0.125;
            if (abs(fan_ang - (k - 0.5) * fan_spread - (k >= 0.5 ? curve_mag : -curve_mag)) > reach) continue;
            vec4 petal = line_of(fi);
            float centre = petal.x + petal.y;

            float side_sign = k >= 0.5 ? 1.0 : -1.0;
            float ang = a - centre - curve_mag * side_sign + global_ang;
            float d_ang = abs(sin(ang * 0.5) * 2.0);
            float half_w = petal.z + petal.w;
            float profile_w = half_w * prof_scale;
            float dist_edge = (d_ang - profile_w) * r_eff;
            if (dist_edge > rim_w * 4.5) continue;

            float blade = 1.0 - smoothstep(-aa, aa, dist_edge);
            float rim = abs(dist_edge) < rim_w * 4.5 ? exp(-(dist_edge * dist_edge) * inv_rim2) : 0.0;
            float veins = 0.0;
            if (blade > 0.001) {
                float mid_d = d_ang * r_eff;
                float rib_d = abs(d_ang - profile_w * 0.52) * r_eff;
                if (mid_d < vein_w * 4.0) veins += exp(-(mid_d * mid_d) * inv_vein2) * 0.55;
                if (rib_d < vein_w * 4.0) veins += exp(-(rib_d * rib_d) * inv_vein2) * 0.26;
                veins *= blade;
            }

            vec3 tint = mix(p_a, p_b, k);
            col = mix(col, tint * body_grad, blade * glass_k);
            col += tint * (blade * dark_add);

            vec3 spec_col = mix(tint, vec3(1.0), 0.72);
            col += spec_col * (rim * rim_k + veins * vein_k + blade * unlock_glint * 0.18) * spec_fade;
        }
    }

    // Soft inner-lit bud heart glow at the bottom center when locked (no cut-off by height: a
    // `uv.y > 0.45` test used to leave a visible horizontal line across the middle of the screen).
    if (m > 0.0) {
        vec2 bp = vec2((uv.x - 0.5) * aspect, uv.y - 0.84);
        col += mix(a_d, b_d, 0.4) * fast_exp_neg(dot(bp, bp) * 9.0) * 0.22 * m;
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
