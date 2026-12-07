// Particles: depth-parallax geometric bokeh shapes (crisp rings, circles, rounded diamonds)
// with razor-sharp 1 px foreground AA edges and micro-starfield dust.
// Lock: particles spiral gracefully into a luminous constellation behind the clock connected by 1 px lines.
// Unlock: constellation filaments pulse and release particles outward in an airy spiral breath.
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
    // 12 primary constellation anchor nodes framing the lock clock around (0.5 * aspect, 0.26).
    float fi = float(idx);
    float ang = fi * 0.5235987 + 0.25 + sin(t * 0.12 + fi) * 0.04;
    float ring = mod(fi, 2.0) < 0.5 ? 0.23 : 0.34;
    float rx = ring * (1.28 + 0.18 * sin(fi * 2.3));
    float ry = ring * (0.64 + 0.12 * cos(fi * 1.7));
    return vec2(0.5 * aspect + cos(ang) * rx, 0.26 + sin(ang) * ry);
}
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.025 * ub) + 0.5;
    vec2 P = vec2(uv.x * aspect, uv.y);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 c1 = mix(vec3(0.84, 0.89, 0.98), vec3(0.025, 0.05, 0.17), dark_mix);
    vec3 c2 = mix(vec3(0.95, 0.88, 0.96), vec3(0.11, 0.04, 0.25), dark_mix);
    vec3 col = mix(c1, c2, smoothstep(0.0, 1.0, uv.x * 0.65 + uv.y * 0.35));

    // Crisp micro-starfield dust (1 px) across the background.
    if (dark_mix > 0.08) {
        float st = star_layer(uv, aspect, 52.0, 0.955, u_time, 3.4, px);
        col += vec3(0.82, 0.90, 1.0) * st * (0.35 + 0.45 * m) * dark_mix;
    }

    vec3 tint_a = mix(vec3(0.30, 0.46, 0.94), vec3(0.44, 0.76, 1.00), dark_mix);
    vec3 tint_b = mix(vec3(0.62, 0.36, 0.92), vec3(0.72, 0.56, 1.00), dark_mix);

    // Fine 1.1 px constellation connector lines emerging on lock screen behind the clock.
    float line_vis = smoothstep(0.32, 0.92, m) + ub * 0.35 * smoothstep(0.05, 0.55, m);
    if (line_vis > 0.002) {
        float lw = max(px * 1.1, 0.0008);
        for (int i = 0; i < 12; i++) {
            vec2 a = constellation_pos(i, aspect, t);
            vec2 b = constellation_pos(i == 11 ? 0 : i + 1, aspect, t);
            float d = sd_segment(P, a, b);
            float seg = exp(-(d * d) / (lw * lw));
            // Also connect every 2nd star across the inner ring for a crystalline geometry.
            vec2 c = constellation_pos(i + 2 >= 12 ? i - 10 : i + 2, aspect, t);
            float d2 = sd_segment(P, a, c);
            float seg2 = exp(-(d2 * d2) / (lw * lw)) * 0.45;
            col += mix(tint_a, vec3(0.92, 0.97, 1.0), 0.35) * (seg + seg2) * 0.30 * line_vis;
        }
    }

    // 32 layered particles: foreground shapes have razor-sharp 1.1 px AA edges and crisp specular rims.
    for (int i = 0; i < 32; i++) {
        float fi = float(i + 1);
        float depth = 0.25 + 0.75 * hash12(vec2(fi, 2.2));
        float speed = 0.004 + 0.011 * depth;
        vec2 desk = vec2(
            fract(hash12(vec2(fi, 4.4)) + t * speed * 0.55) * aspect,
            fract(hash12(vec2(fi, 6.6)) - t * speed)
        );
        desk += 0.018 * vec2(sin(t * 0.32 + fi), cos(t * 0.26 + fi * 1.3));

        // Lock target: first 12 form the constellation nodes; rest form subtle outer halo stars.
        vec2 lock_p;
        if (i < 12) {
            lock_p = constellation_pos(i, aspect, t);
        } else {
            float ang = hash12(vec2(fi, 1.3)) * 6.2831853 + t * 0.06;
            float rad = 0.38 + 0.34 * hash12(vec2(fi, 8.1));
            lock_p = vec2(0.5 * aspect + cos(ang) * rad * 1.35, 0.36 + sin(ang) * rad * 0.75);
        }

        // Curved spiral path during lock/unlock (unlock adds an outward breath swirl).
        float spiral = (m * (1.0 - m) * 0.16 + ub * 0.09) * (mod(fi, 2.0) < 0.5 ? 1.0 : -1.0);
        vec2 mid = mix(desk, lock_p, m);
        vec2 rel = mid - vec2(0.5 * aspect, 0.30);
        float cs = cos(spiral);
        float sn = sin(spiral);
        vec2 c = vec2(0.5 * aspect, 0.30) + vec2(rel.x * cs - rel.y * sn, rel.x * sn + rel.y * cs)
               * (1.0 + ub * 0.06 * depth);

        vec2 p = P - c;
        float rot = t * 0.12 * (hash12(vec2(fi, 9.9)) - 0.5) + fi;
        float cr = cos(rot);
        float sr = sin(rot);
        p = vec2(p.x * cr - p.y * sr, p.x * sr + p.y * cr);

        float base_s = 0.010 + 0.036 * depth;
        float lock_s = i < 12 ? (px * 3.2) : (px * 1.8);
        float s = mix(base_s, lock_s, m);

        float shape = hash12(vec2(fi, 7.7));
        float d;
        if (m > 0.65 || shape < 0.38) {
            d = length(p) - s;
        } else if (shape < 0.72) {
            // Precision thin ring (1.4 px..2.4 px stroke when crisp).
            float stroke = mix(max(px * 1.3, s * 0.09), px * 1.1, m);
            d = abs(length(p) - s) - stroke;
        } else {
            d = sd_box(p, vec2(s), s * 0.32);
        }

        // Foreground particles have razor-sharp 1.1 px AA; deep background particles stay soft.
        float blur = mix(max(px * 1.1, 0.001 + 0.014 * (1.0 - depth) * (1.0 - depth)), px * 1.2, m);
        float fill = 1.0 - smoothstep(-blur, blur, d);
        float rim = exp(-abs(d) / max(px * 1.25, 0.0009)) * (0.25 + 0.55 * depth) * (1.0 - 0.6 * m);
        vec3 p_col = mix(tint_a, tint_b, hash12(vec2(fi, 3.3)));
        p_col = mix(p_col, vec3(1.0), 0.32 + 0.45 * m + 0.25 * ub);

        float alpha_p = fill * mix(0.11 + 0.24 * depth, i < 12 ? 0.85 : 0.45, m);
        if (dark_mix > 0.45) {
            col = mix(col, p_col, alpha_p * 0.65);
            col += p_col * (alpha_p * 0.45 + rim * 0.42);
            if (i < 12 && m > 0.2) {
                float halo = exp(-dot(p, p) / (max(s * s * 14.0, 1e-5)));
                col += p_col * halo * 0.26 * m;
            }
        } else {
            col = mix(col, p_col, alpha_p);
            col += vec3(1.0) * rim * 0.22;
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
