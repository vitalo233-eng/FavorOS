// Bloom: organic mesh-gradient colour fields with crisp 1.4 px gossamer contour filaments
// and pinpoint sparkling pollen motes for unmistakable 1:1 native sharpness.
// Lock: expansive colour fields condense inward into soft, calm floating orbs in the lower half.
// Unlock: the orbs pulse warmly and bloom outward like a deep inhale with bright contour waves.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.025 * ub) + 0.5;

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    float warp_amp = 0.048 * (1.0 - 0.65 * m);
    float wx = uv.x + warp_amp * (noise(vec2(uv.x * 2.4 + t * 0.032, uv.y * 2.4)) - 0.5);
    float wy = uv.y + warp_amp * (noise(vec2(uv.x * 2.4 + 7.1, uv.y * 2.4 - t * 0.032)) - 0.5);

    vec3 acc = vec3(0.0);
    float wsum = 0.0;
    float contour_acc = 0.0;

    for (int i = 0; i < 5; i++) {
        float fi = float(i);
        vec3 cd = i == 0 ? vec3(0.49, 0.23, 0.93)
                : i == 1 ? vec3(0.13, 0.83, 0.93)
                : i == 2 ? vec3(0.93, 0.28, 0.60)
                : i == 3 ? vec3(0.23, 0.51, 0.96)
                         : vec3(0.08, 0.76, 0.68);
        vec3 cl = i == 0 ? vec3(0.64, 0.50, 0.98)
                : i == 1 ? vec3(0.38, 0.80, 0.96)
                : i == 2 ? vec3(0.98, 0.56, 0.72)
                : i == 3 ? vec3(0.46, 0.66, 0.98)
                         : vec3(0.98, 0.78, 0.52);
        float speed = i == 0 ? 0.071 : i == 1 ? 0.053 : i == 2 ? 0.047 : i == 3 ? 0.061 : 0.039;
        float ph = i == 0 ? 0.0 : i == 1 ? 1.7 : i == 2 ? 3.1 : i == 3 ? 4.4 : 5.6;
        float desk_rad = i == 0 ? 0.42 : i == 1 ? 0.38 : i == 2 ? 0.34 : i == 3 ? 0.40 : 0.30;

        vec2 desk_c = vec2(0.5 + 0.38 * sin(t * speed + ph), 0.5 + 0.34 * cos(t * speed * 1.31 + ph * 0.7));
        // Lock: condense into 5 calm softly glowing orbs arranged gently across the lower arc.
        float lock_ang = -0.35 + fi * 0.68 + sin(t * 0.10 + fi) * 0.06;
        vec2 lock_c = vec2(0.5 + 0.26 * cos(lock_ang), 0.68 + 0.14 * sin(lock_ang * 1.3));
        vec2 c = mix(desk_c, lock_c, m);
        float rad = mix(desk_rad, 0.105 + 0.02 * sin(fi * 2.1), m) * (1.0 + 0.16 * ub);

        vec2 d = vec2((wx - c.x) * aspect, wy - c.y);
        float dist = length(d);
        float f = exp(-dot(d, d) / (rad * rad) * mix(2.2, 3.0, m));
        wsum += f;
        vec3 col_i = mix(cl, cd, dark_mix);
        acc += col_i * f;

        // Crisp 1.4 px luminous orb rim / gossamer iso-contour ring for sharp 1:1 definition.
        float ring_r = rad * mix(0.62, 0.52, m);
        float rd = abs(dist - ring_r);
        float rw = max(px * 1.45, 0.0011);
        float ring = exp(-(rd * rd) / (rw * rw)) * (0.28 + 0.45 * ub + 0.18 * m);
        contour_acc += ring;
        acc += mix(col_i, vec3(1.0), 0.55) * ring * mix(0.32, 0.44, dark_mix);
    }

    vec3 base = mix(vec3(0.93, 0.94, 0.98), vec3(0.028, 0.036, 0.088), dark_mix);
    vec3 dark_col = base + (vec3(1.0) - exp(-acc * mix(1.15, 0.92, m))) * 0.92;
    vec3 light_col = mix(base, acc / (wsum + 1e-4), (1.0 - exp(-wsum * 1.8)) * 0.88);
    vec3 col = mix(light_col, dark_col, dark_mix);

    // Subtle crisp iso-contour filaments tracing the smooth energy field (<= 1.5 px wide).
    float field_f = wsum * 5.2 + 0.35 * sin(t * 0.25);
    float iso_d = abs(fract(field_f) - 0.5) / 5.2;
    float iso_w = max(px * 1.5, 0.0012);
    float iso = exp(-(iso_d * iso_d) / (iso_w * iso_w * 4.0)) * smoothstep(0.18, 0.65, wsum);
    col += mix(vec3(0.35, 0.45, 0.90), vec3(0.88, 0.94, 1.0), dark_mix)
         * iso * (0.14 + 0.22 * ub) * (1.0 - 0.55 * m);

    // Pinpoint 1-2 px sparkling light pollen motes drifting softly.
    float motes = star_layer(uv + vec2(t * 0.003, -t * 0.004), aspect, 36.0, 0.955, u_time * 1.1, 8.4, px);
    col += mix(vec3(0.40, 0.55, 1.0), vec3(0.95, 0.97, 1.0), dark_mix)
         * motes * (0.55 + 0.35 * ub) * (0.55 + 0.45 * (1.0 - m));

    if (ub > 0.001) {
        float r = length(vec2((uv.x - 0.5) * aspect, uv.y - 0.54));
        float f = u_burst * 1.25;
        float rw = max(px * 4.0, 0.004);
        col += vec3(0.75, 0.88, 1.0) * (exp(-(r - f) * (r - f) / (rw * rw * 6.0)) * 0.26 + exp(-(r - f) * (r - f) * 140.0) * 0.24) * ub;
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
