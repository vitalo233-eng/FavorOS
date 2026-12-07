// Aurora: crisp northern-lights curtains with fine vertical striations, 1-2 px luminous lower rims,
// multi-layer pinpoint stars and bokeh fireflies.
// Lock: curtains descend and dim out, leaving a serene low glow below the clock and crisp night stars.
// Unlock: an upward shimmering inhale sweeps fresh curtains back across the sky.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.24 + u_phase;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.022 * ub) + 0.5;
    float u = uv.x;
    float v = uv.y;
    float x = u * aspect;

    vec3 deep_dark = vec3(8.0, 14.0, 40.0) / 255.0;
    vec3 a_dark = vec3(47.0 / 255.0, 214.0 / 255.0, 1.0);
    vec3 b_dark = vec3(128.0 / 255.0, 92.0 / 255.0, 1.0);
    vec3 e_dark = vec3(42.0 / 255.0, 240.0 / 255.0, 185.0 / 255.0);

    float lm = m * 0.90;
    vec3 c_deep = mix(mix(vec3(0.84, 0.90, 0.98), deep_dark, lm), deep_dark, u_dark);
    vec3 c_a = mix(mix(vec3(0.10, 0.66, 0.96), a_dark, lm), a_dark, u_dark);
    vec3 c_b = mix(mix(vec3(0.48, 0.36, 0.94), b_dark, lm), b_dark, u_dark);
    vec3 c_e = mix(mix(vec3(0.14, 0.74, 0.64), e_dark, lm), e_dark, u_dark);
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    // Deep night-to-horizon sky gradient + subtle nebula mist.
    vec3 col = mix(c_deep * 0.62, c_deep * 1.45, smoothstep(0.0, 1.0, v));
    float neb = fbm4(vec2(x * 1.35 + t * 0.05, v * 1.45 - t * 0.03));
    float neb_hi = noise(vec2(x * 7.5 + t * 0.14, v * 5.0 - t * 0.09));
    float neb_gain = (0.18 + 0.10 * u_energy) * (1.0 - 0.55 * m) * (1.0 + 0.25 * ub);
    col += mix(c_a, c_b, neb) * (neb * neb * 0.85 + neb_hi * 0.08) * neb_gain;

    // Crisp 1-2 px pinpoint starfield (visible in upper sky, brightens gently on lock screen).
    if (dark_mix > 0.05) {
        float s1 = star_layer(uv, aspect, 28.0, 0.94, u_time, 1.7, px);
        float s2 = star_layer(uv, aspect, 62.0, 0.965, u_time * 1.3, 5.3, px);
        float sky_mask = smoothstep(0.92, 0.12, v);
        float star_vis = dark_mix * sky_mask * (0.65 + 0.45 * m + 0.20 * ub);
        vec3 star_tint = mix(vec3(0.84, 0.92, 1.0), vec3(1.0, 0.96, 0.88), hash12(floor(uv * 80.0)));
        col += star_tint * (s1 * 0.85 + s2 * 0.55) * star_vis;
    }

    // Three striated northern-lights curtains with crisp vertical filaments and sharp 1.5 px lower edge.
    float curtain_fade = (1.0 - 0.86 * m) * (1.0 + 0.38 * ub);
    float energy = 0.60 + 0.40 * u_energy;
    for (int i = 0; i < 3; i++) {
        float fi = float(i);
        float freq = i == 0 ? 1.45 : (i == 1 ? 2.05 : 1.15);
        float amp = i == 0 ? 0.095 : (i == 1 ? 0.062 : 0.115);
        float rph = i == 0 ? 0.0 : (i == 1 ? 2.2 : 4.1);
        float y0 = i == 0 ? 0.56 : (i == 1 ? 0.67 : 0.46);
        float tm = i == 0 ? 1.00 : (i == 1 ? 0.82 : 1.20);
        float rt = t * tm;

        float n_base = fbm4(vec2(x * 1.5 + rt * 0.14, rph));
        // Lock descends curtains down toward bottom; unlock lifts with a gentle inhale swell.
        float descend = m * (0.28 + 0.06 * fi);
        float lift = ub * (0.048 - 0.01 * fi) * sin(u * 3.14159);
        float wave = amp * (1.0 - 0.45 * m) * sin(x * freq + rt + rph)
                   + 0.022 * sin(x * (freq * 2.8) - rt * 1.4 + rph * 1.7)
                   + 0.065 * (n_base - 0.5) * (1.0 - 0.4 * m);
        float ry = y0 + wave + descend - lift;

        // Vertical curtain extends upward (v < ry) from the sharp luminous lower edge.
        float above = ry - v;
        float dist = abs(v - ry);

        // Fine vertical aurora rays (high-frequency crisp striations along x, <= 2 px features).
        float ray_coord = x * (24.0 + 10.0 * fi) + sin(x * 4.5 + rt * 0.9) * 1.8 - rt * (1.6 + 0.5 * fi);
        float rays_a = noise(vec2(ray_coord, v * 2.4 + fi * 3.1));
        float rays_b = noise(vec2(ray_coord * 2.7 + 11.3, v * 4.0 - rt * 0.35));
        float filaments = pow(clamp(rays_a * 0.62 + rays_b * 0.38, 0.0, 1.0), 2.3);
        float fine_threads = smoothstep(0.62, 0.94, rays_b) * (0.45 + 0.55 * rays_a);

        // Razor-sharp 1.6 px luminous lower rim + silky upward veil + soft lower glow.
        float rim_w = max(px * 1.65, 0.0011);
        float sharp_rim = exp(-(dist * dist) / (rim_w * rim_w));
        float thin_core = exp(-(dist * dist) / (rim_w * rim_w * 9.0));
        float curtain_h = (0.22 - 0.03 * fi) * (1.0 - 0.55 * m) * (1.0 + 0.18 * ub);
        float veil = smoothstep(-0.012, 0.006, above) * exp(-max(above, 0.0) / max(curtain_h, 0.02));
        float lower_glow = exp(-max(-above, 0.0) / 0.032) * 0.25;

        float flow = 0.48 + 0.52 * sin(x * 2.4 - rt * 1.5 + rph * 2.7);
        float weight = (sharp_rim * (0.78 + 0.65 * fine_threads)
                      + thin_core * (0.35 + 0.50 * filaments)
                      + veil * (0.24 + 0.72 * filaments + 0.42 * fine_threads)
                      + lower_glow * 0.45) * flow * energy * curtain_fade;

        vec3 r_low = i == 0 ? c_e : (i == 1 ? c_a : mix(c_a, c_e, 0.4));
        vec3 r_high = i == 0 ? c_a : (i == 1 ? c_b : c_b);
        vec3 r_col = mix(r_low, r_high, clamp(above / max(curtain_h, 0.05), 0.0, 1.0));
        r_col = mix(r_col, vec3(0.90, 0.99, 1.0), sharp_rim * 0.32 * (0.6 + 0.4 * ub));

        if (dark_mix < 0.45) {
            col = mix(col, mix(r_col, c_deep, 0.15), clamp(weight * 0.42, 0.0, 0.75));
        } else {
            col += r_col * weight * (i == 0 ? 0.74 : (i == 1 ? 0.56 : 0.44));
        }
    }

    // Quiet, serene glow settling below the lock-screen clock (around y = 0.40..0.46) when locked.
    if (m > 0.005) {
        vec2 gpos = vec2((u - 0.5) * aspect * 0.72, (v - 0.44) * 2.4);
        float gdist = length(gpos);
        float quiet_glow = exp(-gdist * gdist * 2.5) * (0.85 + 0.15 * sin(t * 1.3 + x * 1.4));
        // Soft curved misty aurora wisp under the clock (fades organically toward edges).
        float wisp_y = 0.46 + 0.028 * pow((u - 0.5) * 2.0, 2.0) + 0.008 * sin(x * 2.2 + t * 0.7);
        float wisp_d = abs(v - wisp_y);
        float wisp_env = exp(-pow((u - 0.5) * 3.1, 2.0));
        float wisp = (exp(-(wisp_d * wisp_d) / (0.018 * 0.018)) * 0.35
                    + exp(-(wisp_d * wisp_d) / (max(px * 2.2, 0.0018) * max(px * 2.2, 0.0018))) * 0.14) * wisp_env;
        vec3 q_col = mix(c_a, c_b, 0.5 + 0.5 * sin(u * 2.8 + t * 0.5));
        col += q_col * (quiet_glow * 0.28 + wisp * 0.50) * m;
    }

    // Crisp pinpoint spark motes + soft drifting fireflies.
    for (int i = 0; i < 16; i++) {
        float fi = float(i + 1);
        float hx = hash12(vec2(fi, 1.7));
        float hy = hash12(vec2(fi, 9.2));
        float speed = 0.014 + 0.018 * hash12(vec2(fi, 3.3));
        vec2 desk = vec2(hx * aspect, fract(hy - t * speed));
        // On lock, fireflies drift down gently toward the quiet lower aura.
        vec2 lock_p = vec2((0.20 + hx * 0.60) * aspect, 0.46 + hy * 0.42);
        vec2 c = mix(desk, lock_p, m);
        c.y -= ub * 0.05 * (0.4 + 0.6 * hy);
        float tw = 0.5 + 0.5 * sin(u_time * (0.8 + hash12(vec2(fi, 2.4)) * 1.5) + fi);
        float df = length(vec2(x, v) - c);
        float core_r = px * (1.2 + 1.0 * hash12(vec2(fi, 5.1)));
        float halo_r = 0.008 + 0.014 * hash12(vec2(fi, 5.1));
        vec3 fc = mix(c_a, c_b, hash12(vec2(fi, 7.7)));
        float spark = exp(-(df * df) / (core_r * core_r)) * 0.65
                    + exp(-df / halo_r) * 0.10;
        col += mix(fc, vec3(1.0), 0.45) * spark * tw * (1.0 - 0.45 * m + 0.45 * ub);
    }

    // Unlock gentle luminous breath wave sweeping upward.
    if (ub > 0.001) {
        float front = 0.92 - u_burst * 0.95;
        float wd = abs(v - front);
        float wave_rim = exp(-(wd * wd) / (max(px * 3.0, 0.002) * max(px * 3.0, 0.002))) * 0.18
                       + exp(-wd * 16.0) * 0.14;
        col += mix(c_e, c_a, u) * wave_rim * ub;
    }

    // Vignette + lock screen clock readability veil.
    vec2 vd = vec2((u - 0.5) * aspect * 0.88, (v - 0.5) * 1.08);
    float vig = sstep(1.30, 0.35, length(vd));
    col *= mix(mix(0.84, 0.58, dark_mix), 1.0, vig);
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
