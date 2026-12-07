// Folds: stacked architectural silk/paper gradient sheets crossing diagonally with razor-sharp
// 1.2 px edges, crisp 1.5 px specular fold highlights, fine directional paper weave and cast shadows.
// Lock: sheets fold smoothly together toward the lower-right diagonal, clearing a deep calm backdrop.
// Unlock: sheets unfurl with a crisp springy ripple and specular gleam racing across the folds.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.11 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    float lm = m * 0.88;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 col = mix(vec3(0.98, 0.93, 0.89), vec3(0.035, 0.025, 0.10), dark_mix);

    // Subtle 1:1 fine diagonal paper-linen micro-grain texture (visible on close inspection).
    float weave_a = sin((v_coords.x * size.x * 0.65 + v_coords.y * size.y * 0.35));
    float weave_b = sin((v_coords.x * size.x * 0.35 - v_coords.y * size.y * 0.65));
    float paper_tex = (weave_a * 0.5 + weave_b * 0.5) * 0.008;

    float aa = max(px * 1.15, 0.0008);
    float hi_w = max(px * 1.55, 0.0011);

    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        float k = fi / 7.0;
        vec3 cd = k < 0.5 ? mix(vec3(0.82, 0.28, 0.40), vec3(0.50, 0.24, 0.84), k * 2.0)
                          : mix(vec3(0.50, 0.24, 0.84), vec3(0.12, 0.24, 0.78), (k - 0.5) * 2.0);
        vec3 cl = k < 0.5 ? mix(vec3(0.96, 0.64, 0.58), vec3(0.76, 0.62, 0.96), k * 2.0)
                          : mix(vec3(0.76, 0.62, 0.96), vec3(0.50, 0.66, 0.96), (k - 0.5) * 2.0);
        vec3 sheet = mix(cl, cd, dark_mix);

        // Desktop: fanned diagonal sheets. Lock: sheets fold tightly downward into a sleek stack.
        float desk_base = -0.06 + fi * 0.145 + 0.19 * uv.x;
        float lock_base = 0.44 + fi * 0.072 + 0.26 * uv.x;
        float wave_amp = mix(1.0, 0.20, m) * (1.0 + 0.35 * ub);
        float ripple = ub * 0.028 * sin(uv.x * 5.2 - k * 3.1 + 1.2);
        float edge = mix(desk_base, lock_base, m)
                   + 0.055 * wave_amp * sin(x * (1.15 + k * 0.45) + t * (1.0 + 0.35 * k) + fi * 1.9)
                   + 0.018 * wave_amp * sin(x * 3.4 - t * 0.75 + fi)
                   + ripple;

        float dy = uv.y - edge;
        float inside = smoothstep(-aa, aa, dy);
        float depth = clamp(dy / mix(0.16, 0.085, m), 0.0, 1.0);
        vec3 lit = sheet * (mix(1.02, 0.94, dark_mix) - 0.44 * depth) + vec3(paper_tex);

        // Soft cast shadow falling onto the sheet behind just above the fold edge.
        float shadow = (1.0 - inside) * exp(-max(-dy, 0.0) * mix(34.0, 52.0, m)) * mix(0.12, 0.28, dark_mix);
        col *= 1.0 - shadow;

        col = mix(col, lit, inside);

        // Razor-sharp 1.5 px specular highlight right on the paper edge + faint grazing rim.
        float spec = exp(-(dy * dy) / (hi_w * hi_w));
        float sheen = exp(-max(dy, 0.0) / (px * 12.0)) * 0.09;
        float gleam = 0.55 + 0.45 * sin(x * 2.2 - fi * 0.9 + t * 0.8);
        vec3 rim_col = mix(vec3(1.0, 0.96, 0.94), sheet * 1.35 + vec3(0.3), 0.35);
        col += rim_col * (spec * (0.28 + 0.24 * ub) * gleam + sheen) * (1.0 - 0.25 * m);
    }

    // Subtle crisp star sparkles in the folded upper dark space when locked.
    if (m > 0.15 && dark_mix > 0.3) {
        float st = star_layer(uv, aspect, 48.0, 0.965, u_time, 6.2, px);
        col += vec3(0.90, 0.92, 1.0) * st * 0.40 * smoothstep(0.15, 0.9, m) * smoothstep(0.65, 0.05, uv.y);
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
