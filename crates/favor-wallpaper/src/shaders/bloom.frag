// Bloom: organic mesh-gradient colour fields with crisp 1.4 px gossamer contour filaments
// and pinpoint sparkling pollen motes, harmonized around u_accent.
// Lock: expansive colour fields condense inward into soft, calm floating orbs in the lower half.
// Unlock: the orbs pulse warmly and bloom outward like a deep inhale with bright contour waves.
// The five lights: rows 0-4 their centres, 5-9 their radii.
vec4 line_at(float fi) {
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    float tf = t + u_bass_time * 6.0;
    float row = fi;
    fi = mod(row, 5.0);
    int i = int(fi + 0.5);
    float speed = i == 0 ? 0.071 : i == 1 ? 0.053 : i == 2 ? 0.047 : i == 3 ? 0.061 : 0.039;
    float ph = i == 0 ? 0.0 : i == 1 ? 1.7 : i == 2 ? 3.1 : i == 3 ? 4.4 : 5.6;
    float desk_rad = i == 0 ? 0.42 : i == 1 ? 0.38 : i == 2 ? 0.34 : i == 3 ? 0.40 : 0.30;

    vec2 desk_c = vec2(0.5 + 0.38 * sin(tf * speed + ph), 0.5 + 0.34 * cos(tf * speed * 1.31 + ph * 0.7));
    float lock_ang = -0.35 + fi * 0.68 + sin(t * 0.10 + fi) * 0.06;
    vec2 lock_c = vec2(0.5 + 0.26 * cos(lock_ang), 0.68 + 0.14 * sin(lock_ang * 1.3));
    vec2 c = mix(desk_c, lock_c, m);
    float rad = mix(desk_rad, 0.105 + 0.02 * sin(fi * 2.1), m) * (1.0 + 0.16 * ub);
    return row > 4.5 ? vec4(fine(rad), 0.0, 1.0) : vec4(fine(c.x), fine(c.y));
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
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.025 * ub) + 0.5;

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    float al = audio_level();
    float vis = audio_vis();
    // The bass speeds the colour flow up (a clock that only runs with the bass: no jumps).
    float tf = t + u_bass_time * 6.0;
    float warp_amp = 0.044 * (1.0 - 0.65 * m);
    float wx = uv.x + warp_amp * (0.65 * sin(uv.y * 4.2 + tf * 0.14) + 0.35 * cos(uv.x * 3.1 - uv.y * 2.7 - tf * 0.10));
    float wy = uv.y + warp_amp * (0.65 * cos(uv.x * 3.8 - tf * 0.12) + 0.35 * sin(uv.y * 3.5 + uv.x * 2.3 + tf * 0.09));

    // 5 harmonious mesh-gradient blob colours anchored on u_accent.
    vec3 a0 = accent_hi();
    vec3 a1 = accent_pos();                             // +42 deg
    vec3 a2 = accent_neg();                             // -36 deg
    vec3 a3 = hue_rot(a0, 0.2588, 0.9659);              // +75 deg
    vec3 a4 = hue_rot(a0, 0.3420, -0.9397);             // -70 deg

    vec3 acc = vec3(0.0);
    float wsum = 0.0;
    float rw = max(hair_px() * 1.45, 0.0011);
    float inv_rw2 = 1.0 / (rw * rw);
    float exp_k = mix(2.2, 3.0, m);
    float ring_gain = (0.28 + 0.45 * ub + 0.18 * m + 0.30 * al) * mix(0.32, 0.44, dark_mix);
    float ring_ratio = mix(0.62, 0.52, m);

    for (int i = 0; i < 5; i++) {
        float fi = float(i);
        vec3 cd = i == 0 ? a1 : i == 1 ? a0 : i == 2 ? a3 : i == 3 ? a2 : a4;
        vec3 cl = mix(vec3(1.0), cd, 0.62);
        vec4 at = line_of(fi);
        vec2 c = vec2(at.x + at.y, at.z + at.w);
        vec4 radius = line_of(fi + 5.0);
        float rad = radius.x + radius.y;

        vec2 d = vec2((wx - c.x) * aspect, wy - c.y);
        float d2 = dot(d, d);
        float f = exp(-d2 / (rad * rad) * exp_k);
        wsum += f;
        vec3 col_i = mix(cl, cd, dark_mix);
        acc += col_i * f;

        // Exact-width 1.4 px orb rim via |d^2 - r^2| / (2r), skipping exp when far from ring.
        float ring_r = rad * ring_ratio;
        float rd = abs(d2 - ring_r * ring_r) / (2.0 * ring_r);
        if (rd < rw * 4.5) {
            float ring = exp(-(rd * rd) * inv_rw2 * 1.15) * ring_gain;
            acc += mix(col_i, vec3(1.0), 0.55) * ring;
        }
    }

    vec3 base = mix(accent_light_bg(vec3(0.93, 0.94, 0.98), 0.65), accent_deep(vec3(0.026, 0.034, 0.084), 0.48), dark_mix);
    vec3 col;
    if (dark_mix > 0.995) {
        col = base + (vec3(1.0) - exp(-acc * mix(1.15, 0.92, m))) * 0.92;
    } else if (dark_mix < 0.005) {
        col = mix(base, acc / (wsum + 1e-4), (1.0 - exp(-wsum * 1.8)) * 0.88);
    } else {
        vec3 dark_col = base + (vec3(1.0) - exp(-acc * mix(1.15, 0.92, m))) * 0.92;
        vec3 light_col = mix(base, acc / (wsum + 1e-4), (1.0 - exp(-wsum * 1.8)) * 0.88);
        col = mix(light_col, dark_col, dark_mix);
    }

    // Louder music, richer and brighter colour.
    col = max(mix(vec3(dot(col, vec3(0.299, 0.587, 0.114))), col, 1.0 + 0.40 * al * vis) * (1.0 + 0.12 * al * vis), 0.0);

    // Bass beats send glowing waves out from the centre along the contour lines.
    float rc = length(vec2((uv.x - 0.5) * aspect, uv.y - 0.5));
    float wave = 0.0;
    for (int j = 0; j < 4; j++) {
        float age = j == 0 ? u_beats.x : (j == 1 ? u_beats.y : (j == 2 ? u_beats.z : u_beats.w));
        if (age > 2.5) continue;
        float q = (rc - age * 0.75) / 0.09;
        wave += fast_exp_neg(q * q) * exp(-age * 1.1) * smoothstep(0.0, 0.05, age);
    }
    wave *= vis;

    // Subtle crisp iso-contour filaments tracing the smooth energy field (<= 1.5 px wide).
    float field_f = wsum * 5.2 + 0.35 * sin(t * 0.25);
    float iso_d = abs(fract(field_f) - 0.5) * (1.0 / 5.2);
    float iso_w = max(hair_px() * 1.5, 0.0012);
    if (iso_d < iso_w * 7.0 && wsum > 0.18) {
        float iso = exp(-(iso_d * iso_d) / (iso_w * iso_w * 3.5)) * smoothstep(0.18, 0.65, wsum);
        col += mix(accent_for_light(a0), mix(vec3(0.90, 0.95, 1.0), a0, 0.35), dark_mix)
             * iso * (0.14 + 0.22 * ub + 1.3 * wave) * (1.0 - 0.55 * m);
    }

    // Pinpoint 1-2 px sparkling light pollen motes drifting softly.
    float motes = star_layer(uv + vec2(t * 0.003, -t * 0.004), aspect, 36.0, 0.955, u_time * 1.1, 8.4, px);
    col += mix(accent_for_light(a0), mix(vec3(0.95, 0.97, 1.0), a0, 0.25), dark_mix)
         * motes * (0.55 + 0.35 * ub + 1.5 * ah) * (0.55 + 0.45 * (1.0 - m));

    if (ub > 0.001) {
        float r = length(vec2((uv.x - 0.5) * aspect, uv.y - 0.54));
        float dr = r - u_burst * 1.25;
        float wr = max(px * 4.0, 0.004);
        col += mix(vec3(0.85, 0.92, 1.0), a0, 0.40)
             * (fast_exp_neg((dr * dr) / (wr * wr * 6.0)) * 0.26 + fast_exp_neg((dr * dr) * 140.0) * 0.24) * ub;
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
