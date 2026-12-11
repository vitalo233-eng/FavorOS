// Folds: stacked architectural silk/paper gradient sheets crossing diagonally with razor-sharp
// 1.2 px edges, crisp 1.5 px specular fold highlights, fine directional paper weave and cast shadows.
// Harmoniously tinted by u_accent; lock folds sheets smoothly down over a rich deep in-tone sky.
// Unlock: sheets unfurl with a crisp springy ripple and specular gleam racing across the folds.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time * 0.11 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    float lm = m * 0.88;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    // Rich deep in-tone backdrop (e.g. deep twilight indigo-violet) with gentle vertical gradient.
    vec3 bg_dark_top = accent_deep(vec3(0.024, 0.018, 0.072), 0.55);
    vec3 bg_dark_bot = accent_deep(vec3(0.055, 0.036, 0.135), 0.62);
    vec3 bg_light_top = accent_light_bg(vec3(0.97, 0.94, 0.92), 0.65);
    vec3 bg_light_bot = accent_light_bg(vec3(0.92, 0.90, 0.97), 0.70);
    vec3 col = mix(mix(bg_light_top, bg_light_bot, uv.y), mix(bg_dark_top, bg_dark_bot, uv.y), dark_mix);

    // Subtle crisp star sparkles in the folded upper dark space when locked (rendered behind sheets).
    if (m > 0.15 && dark_mix > 0.3 && uv.y < 0.72) {
        float st = star_layer(uv, aspect, 48.0, 0.965, u_time, 6.2, px);
        col += mix(vec3(0.92, 0.94, 1.0), accent_hi(), 0.25) * st * 0.42
             * smoothstep(0.15, 0.9, m) * smoothstep(0.70, 0.05, uv.y);
    }

    // Subtle 1:1 fine diagonal paper-linen micro-grain texture.
    float weave_a = sin(gl_FragCoord.x * 0.65 + gl_FragCoord.y * 0.35);
    float weave_b = sin(gl_FragCoord.x * 0.35 - gl_FragCoord.y * 0.65);
    float paper_tex = (weave_a + weave_b) * 0.004;

    // 3-stop silk sheet palette derived from u_accent (-36 deg -> accent -> +42 deg).
    vec3 s0_d = mix(accent_neg(), vec3(0.84, 0.32, 0.48), 0.18);
    vec3 s1_d = accent_hi();
    vec3 s2_d = mix(accent_pos() * 0.84, vec3(0.12, 0.22, 0.62), 0.15);

    vec3 s0_l = mix(vec3(1.0), s0_d, 0.52);
    vec3 s1_l = mix(vec3(1.0), s1_d, 0.56);
    vec3 s2_l = mix(vec3(1.0), s2_d, 0.62);

    vec3 s0 = mix(s0_l, s0_d, dark_mix);
    vec3 s1 = mix(s1_l, s1_d, dark_mix);
    vec3 s2 = mix(s2_l, s2_d, dark_mix);

    float aa = max(px * 1.15, 0.0008);
    float hi_w = max(px * 1.55, 0.0011);
    float inv_hi2 = 1.0 / (hi_w * hi_w);
    float inv_sheen = 1.0 / (px * 14.0);
    float shadow_k = mix(34.0, 52.0, m);
    float shadow_amp = mix(0.12, 0.28, dark_mix);
    float wave_amp = mix(1.0, 0.20, m) * (1.0 + 0.35 * ub);
    float al = audio_level();
    float depth_inv = 1.0 / mix(0.16, 0.085, m);
    float lit_top = mix(1.02, 0.94, dark_mix);
    float rim_fade = 1.0 - 0.25 * m;
    float spec_gain = 0.28 + 0.24 * ub + 0.55 * ah;
    shadow_amp *= 1.0 + 0.6 * al;

    // Branchless 8-sheet fold stack (fast on SIMD GPUs, zero wave divergence).
    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        float k = fi * (1.0 / 7.0);
        vec3 sheet = k < 0.5 ? mix(s0, s1, k * 2.0) : mix(s1, s2, (k - 0.5) * 2.0);

        float desk_base = -0.06 + fi * 0.145 + 0.19 * uv.x;
        float lock_base = 0.44 + fi * 0.072 + 0.26 * uv.x;
        float ripple = ub * 0.028 * sin(uv.x * 5.2 - k * 3.1 + 1.2);
        float edge = mix(desk_base, lock_base, m)
                   + 0.055 * wave_amp * sin(x * (1.15 + k * 0.45) + t * (1.0 + 0.35 * k) + fi * 1.9)
                   + 0.018 * wave_amp * sin(x * 3.4 - t * 0.75 + fi)
                   + ripple;
        // Music: lower sheets follow the bass (slow, wide), middle ones the mids, upper ones the
        // highs (quick, small); a bass beat rolls along each sheet, reaching the upper ones later.
        float w_b = 1.0 - smoothstep(0.15, 0.5, k);
        float w_h = smoothstep(0.5, 0.85, k);
        float w_m = 1.0 - w_b - w_h;
        float band = w_b * ab + w_m * am + w_h * ah;
        float flex = sin(x * (0.9 + 1.6 * k) + t * (0.6 + 1.4 * k) + fi * 2.3);
        edge -= (1.0 - 0.8 * m) * band * (0.030 + 0.020 * (1.0 - k) + 0.012 * flex);
        edge -= (1.0 - 0.8 * m) * (0.045 - 0.02 * k) * beat_wave(uv.x - 0.16 * k, 0.9, 0.14);

        float dy = uv.y - edge;
        if (dy < -0.16) continue;
        float inside = smoothstep(-aa, aa, dy);
        float depth = clamp(dy * depth_inv, 0.0, 1.0);
        vec3 lit = sheet * (lit_top - 0.44 * depth) + vec3(paper_tex);

        float shadow = (1.0 - inside) * fast_exp_neg(max(-dy, 0.0) * shadow_k) * shadow_amp;
        col *= 1.0 - shadow;
        col = mix(col, lit, inside);

        // Razor-sharp 1.5 px specular edge + grazing sheen strictly ON the sheet (`* inside`).
        if (dy > -hi_w * 4.5 && dy < px * 56.0) {
            float spec = exp(-min((dy * dy) * inv_hi2, 18.0));
            float sheen = inside * fast_exp_neg(max(dy, 0.0) * inv_sheen) * (0.09 + 0.10 * am + 0.04 * ah);
            float gleam = 0.55 + 0.45 * sin(x * 2.2 - fi * 0.9 + t * (0.8 + 2.5 * ah));
            vec3 rim_col = mix(vec3(1.0, 0.97, 0.96), sheet * 1.35 + vec3(0.28), 0.35);
            col += rim_col * (spec * spec_gain * gleam + sheen) * rim_fade;
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
