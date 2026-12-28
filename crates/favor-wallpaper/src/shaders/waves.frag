// Light Waves: 20 ultra-crisp 1-2 px luminous silk threads flowing across a deep gradient,
// interference shimmer nodes, and pinpoint diamond sparkles tinted harmoniously by u_accent.
// Lock: waves calm into a tranquil flat swell and glide downward, leaving a clean sky for the clock.
// Unlock: buoyant upward breath lifts the bundle with a shimmering crest highlight.
vec4 line_at(float fi) {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.34 + u_phase * 2.5;
    float ux = (v_coords.x - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = ux * aspect;
    float calm = 1.0 - 0.76 * m;
    float centre = mix(0.55, 0.83, m) - 0.045 * ub * sin(ux * 3.14159)
                 + (0.095 * calm) * sin(x * 1.25 + t * 0.55)
                 + (0.036 * calm) * sin(x * 2.65 - t * 0.82);
    // Row 20: the middle of the bundle and the bass beats passing along it.
    if (fi > 19.5) return vec4(fine(centre), beat_wave(ux, 0.85, 0.22), 1.0);
    float spread = mix(0.11, 0.038, m) * (1.0 + 0.16 * ub);
    // Fan: the lower threads open out with the mids, the upper ones with the highs.
    float fan_lo = 1.0 + 1.5 * audio_mid();
    float fan_hi = 1.0 + 1.5 * audio_high();
    float k = fi * (1.0 / 19.0);
    float y = centre
            + (k - 0.5) * (spread + 0.048 * calm * sin(x * 0.92 + t * 0.38 + fi * 0.65)) * (k > 0.5 ? fan_lo : fan_hi)
            + (0.024 * calm) * sin(x * (1.9 + k * 1.65) + t * (0.68 + k * 0.45) + fi * 0.85);
    // This thread's own beat swell: a little later and slower the further it is from
    // the middle; the upper half of the bundle swells up, the lower half down.
    float side = k < 0.5 ? -1.0 : 1.0;
    float spread_k = abs(k - 0.5) * 2.0;
    y += side * (0.018 + 0.042 * spread_k)
       * beat_wave(ux - 0.05 * spread_k - 0.02 * fract(fi * 0.618), 0.85 - 0.12 * spread_k, 0.11);
    float shimmer = 0.30 + 0.70 * (0.5 + 0.5 * sin(x * 3.4 - t * 1.25 + fi * 1.1));
    return vec4(fine(y), shimmer, 1.0);
}

void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time * 0.34 + u_phase * 2.5;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    float x = uv.x * aspect;

    float lm = m * 0.88;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();
    vec3 a_l = accent_for_light(a_d);
    vec3 b_l = accent_for_light(b_d);

    vec3 top_d = accent_deep(vec3(0.015, 0.036, 0.125), 0.52);
    vec3 bot_d = accent_deep(vec3(0.045, 0.105, 0.280), 0.62);
    vec3 top_l = accent_light_bg(vec3(0.68, 0.79, 0.96), 0.72);
    vec3 bot_l = accent_light_bg(vec3(0.90, 0.93, 0.99), 0.75);

    vec3 top = mix(top_l, top_d, dark_mix);
    vec3 bot = mix(bot_l, bot_d, dark_mix);
    vec3 line_a = mix(a_l, a_d, dark_mix);
    vec3 line_b = mix(b_l, b_d, dark_mix);
    vec3 col = mix(top, bot, smoothstep(0.0, 1.0, uv.y));

    // Faint high-altitude star dust in dark/lock mode for crisp upper-sky texture.
    if (dark_mix > 0.1 && uv.y < 0.76) {
        float st = star_layer(uv, aspect, 44.0, 0.965, u_time, 9.1, px);
        col += mix(vec3(0.82, 0.90, 1.0), a_d, 0.25) * st * 0.42 * dark_mix * smoothstep(0.75, 0.05, uv.y);
    }

    // Lock calms wave amplitude and glides the bundle down to y = 0.83; unlock swells gently upward.
    float al = audio_level();
    // Bass beats run along every thread as its own travelling swell (see the thread loop);
    // `pulse` here only bounds the bundle and adds light, it moves nothing.
    vec4 mid_line = line_of(20.0);
    float pulse = mid_line.z;
    float calm = 1.0 - 0.76 * m;
    float centre = mid_line.x + mid_line.y;

    float dy_bundle = uv.y - centre;
    float abs_dy_bundle = abs(dy_bundle);

    // Soft glowing mist hugging the bundle centre.
    // The mist swells and brightens with how loud the music is.
    float band_w = mix(0.15, 0.09, m) * (1.0 + 0.40 * al);
    if (abs_dy_bundle < band_w * 3.2) {
        float q = dy_bundle / band_w;
        col += mix(line_a, line_b, 0.35) * exp(-q * q)
             * mix(0.09, 0.22, dark_mix) * (1.0 - 0.45 * m + 0.35 * ub + 1.10 * al + 0.6 * pulse);
    }

    // 20 physical-pixel-crisp luminous silk filaments (0.95..1.7 px wide), culled outside bundle envelope.
    float spread = mix(0.11, 0.038, m) * (1.0 + 0.16 * ub);
    // Fan: the lower threads open out with the mids, the upper ones with the highs.
    float fan_lo = 1.0 + 1.5 * am;
    float fan_hi = 1.0 + 1.5 * ah;
    float bundle_reach = spread * 0.5 * max(fan_lo, fan_hi) + 0.055 * calm + 0.035 + 0.07 * pulse;
    if (abs_dy_bundle < bundle_reach) {
        float thread_gain = mix(0.40, 0.66, dark_mix) * (1.0 - 0.40 * m + 0.42 * ub + 0.9 * pulse);
        for (int i = 0; i < 20; i++) {
            float fi = float(i);
            float k = fi * (1.0 / 19.0);
            vec4 thread = line_of(fi);
            float y = thread.x + thread.y;
            float d = abs(uv.y - y);
            float w_core = px * (0.95 + 0.75 * abs(k - 0.5) * 2.0);
            if (d > w_core * 14.0) continue;

            float dr = d / w_core;
            float core = dr < 3.6 ? exp(-dr * dr) : 0.0;
            float halo = exp(-dr * (1.0 / 4.5)) * 0.18;
            float shimmer = thread.z;
            float edge_fade = 1.0 - 0.42 * abs(k - 0.5) * 2.0;
            vec3 lc = mix(line_a, line_b, k);
            lc = mix(lc, vec3(0.96, 0.99, 1.0), core * (0.35 + 0.30 * ub));
            float amp = (core * 0.78 + halo) * shimmer * edge_fade * thread_gain;
            if (dark_mix < 0.45) {
                col = mix(col, lc, clamp(amp * 0.65, 0.0, 0.85));
            } else {
                col += lc * amp;
            }
        }
    }

    // O(1) cell-grid crisp 1-2 px diamond sparkles with 4-point micro-glint drifting along the bundle.
    float sparkle_band = mix(0.14, 0.06, m);
    if (abs_dy_bundle < sparkle_band * 1.6) {
        float drift_x = uv.x - t * 0.015 * (0.35 + 0.65 * calm);
        float rel_y = (uv.y - centre + ub * 0.03) / max(sparkle_band, 0.02);
        vec2 sg = vec2(drift_x * aspect * 18.0, rel_y * 3.5);
        vec2 sid = floor(sg);
        float sh = hash12(sid + vec2(3.1, 8.7));
        // Highs light up more sparkles, and brighter.
        if (sh > 0.72 - 0.16 * ah) {
            vec2 sf = fract(sg);
            vec2 spos = vec2(0.18, 0.18) + hash22(sid + vec2(5.3, 2.7)) * 0.64;
            vec2 dp = vec2((sf.x - spos.x) / 18.0, (sf.y - spos.y) * sparkle_band / 3.5);
            float r_px = px * 1.35;
            if (abs(dp.x) < px * 18.0 && abs(dp.y) < px * 18.0) {
                float d2 = dot(dp, dp);
                float core = exp(-d2 / (r_px * r_px));
                float glint = exp(-abs(dp.x) / (px * 0.85)) * exp(-abs(dp.y) / (px * 6.5))
                            + exp(-abs(dp.y) / (px * 0.85)) * exp(-abs(dp.x) / (px * 6.5));
                float tw = 0.45 + 0.55 * sin(u_time * (1.1 + fract(sh * 13.7) * 2.2) + sh * 31.4);
                float env = exp(-rel_y * rel_y * 1.2);
                vec3 sp_col = mix(vec3(0.95, 0.98, 1.0), line_a, 0.25);
                col += sp_col * (core * 0.90 + glint * 0.22) * tw * env * (1.0 - 0.45 * m + 0.55 * ub + 2.2 * ah);
            }
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
