// Petals: curved translucent frosted-glass botanical blades fanning from the base with razor-sharp
// 1.3 px glass rim highlights, delicate 1 px longitudinal veins, and pinpoint light motes.
// Lock: petals close smoothly inward into a serene glowing glass bud centered below the clock.
// Unlock: the bud blooms open with a crisp inhale flare and crystalline specular glint along the veins.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.045 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.020 * ub) + 0.5;

    // Pivot sits just below the bottom edge; slightly lower when closed into a bud.
    vec2 c = vec2(0.5 * aspect, mix(1.22, 1.30, m));
    vec2 p = vec2(uv.x * aspect, uv.y) - c;
    float r = length(p);
    float a = atan(p.y, p.x);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 bg_top = mix(vec3(0.95, 0.92, 0.98), vec3(0.022, 0.016, 0.075), dark_mix);
    vec3 bg_bot = mix(vec3(0.98, 0.94, 0.96), vec3(0.055, 0.028, 0.135), dark_mix);
    vec3 col = mix(bg_top, bg_bot, smoothstep(0.0, 1.0, uv.y));

    if (dark_mix > 0.1) {
        float st = star_layer(uv, aspect, 46.0, 0.962, u_time, 4.8, px);
        col += vec3(0.96, 0.88, 1.0) * st * 0.45 * dark_mix * smoothstep(0.85, 0.08, uv.y);
    }

    // Angular fan spread narrows dramatically on lock (2.2 -> 0.48 rad = closed bud), flares slightly on unlock.
    float fan_spread = mix(2.25, 0.46, m) * (1.0 + 0.10 * ub);
    float max_reach = mix(1.78, 1.02, m) * (1.0 + 0.05 * ub);

    for (int i = 0; i < 9; i++) {
        float fi = float(i);
        float k = fi / 8.0;
        float sway = 0.05 * (1.0 - 0.72 * m) * sin(t * 2.8 + fi * 1.15);
        float centre = -1.5708 + (k - 0.5) * fan_spread + sway;

        // Curve straightens slightly as petals tuck into the bud.
        float curve = mix(0.32, 0.12, m) * (k - 0.5 >= 0.0 ? 1.0 : -1.0);
        float ang = a - centre - curve * (r - 0.55) + sin(t * 1.2) * 0.04 * (1.0 - m);
        // Signed angular distance scaled by radius = true Euclidean distance in screen units!
        float d_ang = abs(sin(ang * 0.5) * 2.0);
        float half_w = mix(0.165 + 0.038 * sin(fi * 1.3), 0.115 + 0.02 * sin(fi * 1.3), m);
        // Taper petal cleanly to a pointed crystalline lotus tip.
        float tip_t = clamp((r - 0.24) / max(max_reach - 0.24, 0.1), 0.0, 1.0);
        float lobe = pow(max(sin(tip_t * 3.14159), 0.0), 0.72);
        float profile_w = half_w * mix(0.42 + 0.65 * lobe, 0.02 + 1.02 * lobe, m);
        float dist_edge = (d_ang - profile_w) * max(r, 0.25);

        // Razor-sharp 1.3 px AA glass edge + crisp 1.5 px glass rim specular.
        float aa = max(px * 1.3, 0.0009);
        float blade = 1.0 - smoothstep(-aa, aa, dist_edge);
        float rim_w = max(px * 1.5, 0.0011);
        float rim = exp(-(dist_edge * dist_edge) / (rim_w * rim_w));

        // Delicate 1.0 px central vein + side micro-ribs inside each glass petal.
        float mid_d = d_ang * max(r, 0.25);
        float vein_w = max(px * 1.0, 0.0008);
        float vein = exp(-(mid_d * mid_d) / (vein_w * vein_w)) * blade * 0.55;
        float rib_d = abs(d_ang - profile_w * 0.52) * max(r, 0.25);
        float rib = exp(-(rib_d * rib_d) / (vein_w * vein_w)) * blade * 0.26;

        float fade = smoothstep(0.22, 0.44, r) * (1.0 - smoothstep(max_reach - 0.02, max_reach + 0.01, r));
        vec3 cd = mix(vec3(0.96, 0.28, 0.56), vec3(0.32, 0.48, 1.00), k);
        vec3 cl = mix(vec3(1.00, 0.54, 0.66), vec3(0.48, 0.64, 1.00), k);
        vec3 tint = mix(cl, cd, dark_mix);

        float body_grad = 0.65 + 0.52 * (1.0 - tip_t);
        float glass_alpha = blade * fade * mix(0.44, 0.38, m);
        col = mix(col, tint * body_grad, glass_alpha);
        if (dark_mix > 0.4) {
            col += tint * blade * fade * 0.14 * (1.0 - 0.3 * m + 0.35 * ub);
        }

        // Specular glint travelling stem-to-tip during unlock bloom.
        float glint_r = mix(0.35, max_reach, clamp(u_burst * 1.25, 0.0, 1.0));
        float unlock_glint = ub * exp(-pow((r - glint_r) / 0.14, 2.0)) * 0.55;
        vec3 spec_col = mix(tint, vec3(1.0), 0.72);
        col += spec_col * (rim * (0.34 + 0.32 * ub) + (vein + rib) * (0.28 + 0.36 * ub) + blade * unlock_glint * 0.18)
             * fade * (1.0 - 0.28 * m);
    }

    // Soft inner-lit bud heart glow at the bottom center when locked.
    if (m > 0.05) {
        vec2 bp = vec2((uv.x - 0.5) * aspect, uv.y - 0.84);
        col += vec3(0.76, 0.44, 0.94) * exp(-dot(bp, bp) * 9.0) * 0.20 * m;
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
