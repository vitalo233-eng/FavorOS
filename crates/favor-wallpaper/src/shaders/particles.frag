// Particles: 3-layer O(1) cell-grid depth-parallax geometric bokeh shapes (crisp rings, circles,
// rounded diamonds) with razor-sharp 1 px foreground AA edges, micro-starfield dust, and a
// luminous 12-node lock-screen constellation behind the clock, tinted harmoniously by u_accent.
// Lock: bokeh particles swirl gently away as a crisp 1 px constellation crystallizes behind the clock.
// Unlock: constellation filaments pulse and release bokeh outward in an airy spiral breath.
float sd_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
float sd_segment(vec2 p, vec2 a, vec2 b) {
    vec2 pa = p - a;
    vec2 ba = b - a;
    float h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * h);
}
vec2 constellation_pos(int idx, float aspect, float t) {
    float fi = float(idx);
    float ang = fi * 0.5235987 + 0.25 + sin(t * 0.12 + fi) * 0.04;
    float ring = mod(fi, 2.0) < 0.5 ? 0.23 : 0.34;
    float rx = ring * (1.28 + 0.18 * sin(fi * 2.3));
    float ry = ring * (0.64 + 0.12 * cos(fi * 1.7));
    return vec2(0.5 * aspect + cos(ang) * rx, 0.26 + sin(ang) * ry);
}
// Bass shockwave: each beat sends an invisible ring out from the screen centre; returns how
// strongly the ring is passing through a point `dist` (aspect units) from the centre right now.
float shock(float dist) {
    float sum = 0.0;
    for (int i = 0; i < 4; i++) {
        float age = i == 0 ? u_beats.x : (i == 1 ? u_beats.y : (i == 2 ? u_beats.z : u_beats.w));
        if (age > 2.5) continue;
        float d = (dist - age * 1.15) / 0.11;
        sum += exp(-d * d) * exp(-age * 0.9);
    }
    return min(sum, 1.4) * audio_vis();
}

// O(1) cell-grid parallax bokeh layer (zero per-particle loop!).
vec3 bokeh_layer(
    vec3 col, vec2 P, float density, float depth, float seed,
    float t, float px, float m, float ub, float dark_mix, vec3 tint_a, vec3 tint_b
) {
    float speed = 0.004 + 0.011 * depth;
    vec2 flow = P + vec2(-t * speed * 0.55, t * speed);
    vec2 g = flow * density;
    vec2 id = floor(g);
    float h = hash12(id + vec2(seed * 5.1, 3.7));
    if (h < 0.42) return col;

    vec2 f = fract(g);
    vec2 rnd = hash22(id + vec2(seed * 9.3, 1.9));
    vec2 center = vec2(0.34, 0.34) + rnd * 0.32
                + 0.04 * vec2(sin(t * 0.32 + h * 17.0), cos(t * 0.26 + h * 23.0));
    vec2 p = (f - center) / density;

    // Music, by layer: the near layer jumps and grows as the bass shockwave passes it, the
    // middle layer's rims glow with the mids, the far layer twinkles with the highs. Every
    // particle changes only inside its own cell: nothing around it moves.
    vec2 scr = P - p - vec2(0.5 * size.x / max(size.y, 1.0), 0.5);
    float hit = shock(length(scr));
    float near_k = smoothstep(0.75, 0.9, depth);
    float mid_k = smoothstep(0.45, 0.6, depth) * (1.0 - near_k);
    float far_k = 1.0 - smoothstep(0.35, 0.5, depth);
    float am = audio_mid();
    float twinkle = far_k * audio_high() * (0.5 + 0.5 * sin(t * 7.0 + h * 41.0));

    float s_raw = (0.012 + 0.032 * depth) * (0.72 + 0.45 * fract(h * 13.7)) * (1.0 + 0.06 * ub + 0.45 * hit * near_k);
    // Keep every circle, ring, and 45-deg rotated square strictly inside its cell (zero edge clipping).
    float s = min(s_raw, 0.150 / density);
    p.y += s * 0.55 * hit * near_k;
    float blur = max(px * 1.1, 0.001 + 0.014 * (1.0 - depth) * (1.0 - depth));
    float cut = s * 1.55 + blur + px * 6.0;
    if (abs(p.x) > cut || abs(p.y) > cut) return col;

    float shape = fract(h * 7.31);
    float d;
    if (shape < 0.36) {
        d = length(p) - s;
    } else if (shape < 0.72) {
        float stroke = max(px * 1.35, s * 0.09);
        d = abs(length(p) - s) - stroke;
    } else {
        float rot = t * 0.12 * (rnd.x - 0.5) + h * 6.2831853;
        float cr = cos(rot);
        float sr = sin(rot);
        vec2 rp = vec2(p.x * cr - p.y * sr, p.x * sr + p.y * cr);
        d = sd_box(rp, vec2(s * 0.85), s * 0.28);
    }

    float fill = 1.0 - smoothstep(-blur, blur, d);
    float rim = fast_exp_neg(abs(d) / max(px * 1.25, 0.0009)) * (0.25 + 0.55 * depth) * (1.0 + 1.6 * am * mid_k + 0.8 * hit + 1.5 * twinkle);
    vec3 p_col = mix(tint_a, tint_b, fract(h * 19.3));
    p_col = mix(p_col, vec3(1.0), 0.30 + 0.25 * ub);

    float fade = (1.0 - 0.88 * m) * (1.0 + 0.25 * ub + 0.5 * am * mid_k + 0.6 * hit + 1.8 * twinkle);
    float alpha_p = fill * (0.12 + 0.25 * depth) * fade;
    if (dark_mix > 0.45) {
        col = mix(col, p_col, alpha_p * 0.65);
        col += p_col * (alpha_p * 0.45 + rim * 0.42 * fade);
    } else {
        col = mix(col, p_col, alpha_p);
        col += vec3(1.0) * rim * 0.22 * fade;
    }
    return col;
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float al = audio_level();
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.025 * ub) + 0.5;
    vec2 P = vec2(uv.x * aspect, uv.y);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();
    vec3 c1_d = accent_deep(vec3(0.024, 0.045, 0.155), 0.55);
    vec3 c2_d = mix(vec3(0.06, 0.03, 0.16), b_d * 0.20, 0.58);
    vec3 c1_l = accent_light_bg(vec3(0.84, 0.89, 0.98), 0.72);
    vec3 c2_l = mix(vec3(0.95, 0.91, 0.97), b_d, 0.16);

    vec3 col = mix(mix(c1_l, c1_d, dark_mix), mix(c2_l, c2_d, dark_mix), smoothstep(0.0, 1.0, uv.x * 0.65 + uv.y * 0.35));

    // Crisp micro-starfield dust (1 px) across the background.
    if (dark_mix > 0.08) {
        float st = star_layer(uv, aspect, 52.0, 0.955, u_time, 3.4, px);
        col += mix(vec3(0.86, 0.92, 1.0), a_d, 0.25) * st * (0.38 + 0.48 * m + 0.70 * al) * dark_mix;
    }

    vec3 tint_a = mix(accent_for_light(a_d), a_d, dark_mix);
    vec3 tint_b = mix(accent_for_light(b_d), b_d, dark_mix);
    // Louder music, richer colour.
    float sat = 1.0 + 0.35 * al;
    tint_a = clamp(mix(vec3(dot(tint_a, vec3(0.299, 0.587, 0.114))), tint_a, sat), 0.0, 1.0);
    tint_b = clamp(mix(vec3(dot(tint_b, vec3(0.299, 0.587, 0.114))), tint_b, sat), 0.0, 1.0);

    // Three depth-parallax O(1) bokeh layers (swirl gently during lock/unlock transitions).
    if (m < 0.995) {
        vec2 swirl_c = vec2(0.5 * aspect, 0.30);
        float sp = m * (1.0 - m) * 0.22 + ub * 0.10;
        vec2 rel = P - swirl_c;
        float cs = cos(sp);
        float sn = sin(sp);
        vec2 P_swirl = swirl_c + vec2(rel.x * cs - rel.y * sn, rel.x * sn + rel.y * cs);
        col = bokeh_layer(col, P_swirl, 3.3, 0.32, 1.0, t, px, m, ub, dark_mix, tint_a, tint_b);
        col = bokeh_layer(col, P_swirl, 4.3, 0.66, 2.3, t, px, m, ub, dark_mix, tint_a, tint_b);
        col = bokeh_layer(col, P_swirl, 5.4, 0.94, 4.1, t, px, m, ub, dark_mix, tint_a, tint_b);
    }

    // Lock-screen luminous 12-node constellation behind the clock (only evaluated inside its compact bbox!).
    if (m > 0.02 && abs(P.x - 0.5 * aspect) < 0.56 && abs(P.y - 0.26) < 0.32) {
        float line_vis = smoothstep(0.28, 0.92, m) + ub * 0.35 * smoothstep(0.05, 0.55, m);
        float lw = max(px * 1.1, 0.0008);
        float inv_lw2 = 1.0 / (lw * lw);
        float node_r = px * 3.2;
        float inv_halo2 = 1.0 / max(node_r * node_r * 14.0, 1e-5);
        vec3 line_col = mix(tint_a, vec3(0.94, 0.98, 1.0), 0.35) * (0.30 * line_vis);
        vec3 node_col = mix(mix(tint_a, tint_b, 0.45), vec3(1.0), 0.68);

        vec2 p0 = constellation_pos(0, aspect, t);
        vec2 prev = p0;
        vec2 p1 = constellation_pos(1, aspect, t);
        for (int i = 0; i < 12; i++) {
            vec2 a = prev;
            vec2 b = (i == 11) ? p0 : (i == 0 ? p1 : constellation_pos(i + 1, aspect, t));
            prev = b;
            float d = sd_segment(P, a, b);
            float seg = exp(-min((d * d) * inv_lw2, 18.0));
            col += line_col * seg;

            // Constellation anchor star + halo.
            vec2 dp = P - a;
            float d2 = dot(dp, dp);
            float star_core = 1.0 - smoothstep(node_r - px * 1.2, node_r + px * 1.2, sqrt(d2));
            float halo = fast_exp_neg(d2 * inv_halo2);
            col += node_col * (star_core * 0.85 + halo * 0.26) * m;
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
