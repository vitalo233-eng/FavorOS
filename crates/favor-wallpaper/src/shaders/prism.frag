// Prism: crisp optical dispersion over dark/alabaster glass with 1 px bevel facets, 7 sharp
// spectral bands containing 1.3 px internal caustic filaments, and diamond pinpoint glints.
// Accent shifts the glass atmosphere, spectral emphasis, and focused lock-screen optical beam.
// Lock: the rainbow spectrum collapses smoothly into a single slender accent-tinted optical beam.
// Unlock: an optical inhale flash refracts the beam back out into crisp separated spectral rays.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time * 0.16 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    vec2 p = vec2(uv.x * aspect, uv.y);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();

    vec3 bg_a = mix(accent_light_bg(vec3(0.94, 0.95, 0.99), 0.65), accent_deep(vec3(0.014, 0.018, 0.045), 0.48), dark_mix);
    vec3 bg_b = mix(accent_light_bg(vec3(0.88, 0.91, 0.98), 0.72), accent_deep(vec3(0.032, 0.036, 0.085), 0.56), dark_mix);
    vec3 col = mix(bg_a, bg_b, smoothstep(0.0, 1.0, uv.y));

    // Crisp 1.1 px architectural glass prism facet bevels across the backdrop.
    vec2 n_beam = vec2(0.58672, 0.80979); // normalize(vec2(1.0, 1.38))
    vec2 d_beam = vec2(n_beam.y, -n_beam.x);
    vec2 origin = vec2(0.22 * aspect, 0.0);
    float beam = dot(p - origin, n_beam);
    float along = dot(p - origin, d_beam);

    vec2 nf_a = vec2(0.87622, -0.48192); // normalize(vec2(1.0, -0.55))
    vec2 nf_b = vec2(0.41036, 0.91192);  // normalize(vec2(0.45, 1.0))
    float signed_a = dot(p - vec2(0.32 * aspect, 0.42), nf_a);
    float facet_a = abs(signed_a);
    float facet_b = abs(dot(p - vec2(0.68 * aspect, 0.55), nf_b));
    float bevel_w = max(px * 1.15, 0.0008);
    float inv_bev2 = 1.0 / (bevel_w * bevel_w);
    float bevel = fast_exp_neg((facet_a * facet_a) * inv_bev2) * 0.14
                + fast_exp_neg((facet_b * facet_b) * inv_bev2) * 0.10;
    float side_a = smoothstep(-bevel_w * 2.0, bevel_w * 2.0, signed_a);
    col *= 1.0 + (side_a - 0.5) * mix(0.04, 0.18, dark_mix);
    col += mix(accent_for_light(a_d), mix(vec3(0.74, 0.84, 1.0), a_d, 0.55), dark_mix) * bevel * (1.0 + 0.5 * ub);

    float center_off = mix(0.54, 0.72, m);
    // Fan: the held bass opens the spectrum (100 %); each beat kicks it to 150 % and it springs
    // straight back to the held level, or closes further when the bass stops.
    float kick = smoothstep(0.0, 0.04, u_beats.x) * exp(-u_beats.x * 7.0);
    float fan = ab * (1.0 + 0.5 * kick * audio_vis());
    // Lock: the beam breathes, now and then opening into a slender rainbow and closing again.
    float breathe = smoothstep(0.15, 0.85, 0.5 - 0.5 * cos(u_time * 0.70));
    float spread = (mix(0.044, 0.0012, m) + m * 0.0085 * breathe) * (1.0 + 0.14 * ub + 0.75 * fan * (1.0 - m));
    float al = audio_level();
    float vis = audio_vis() * (1.0 - 0.8 * m);
    float beam_s = uv.y + 0.18 * uv.x;
    float beam_len = smoothstep(1.38, 0.15, beam_s);
    // Bass beats flash out along the beam from the glass.
    float flash = 0.0;
    for (int j = 0; j < 4; j++) {
        float age = j == 0 ? u_beats.x : (j == 1 ? u_beats.y : (j == 2 ? u_beats.z : u_beats.w));
        if (age > 2.0) continue;
        float d = (beam_s - 0.10 - age * 1.1) / 0.12;
        flash += exp(-d * d) * exp(-age * 1.3);
    }
    flash *= vis;

    // Coarse corridor guard outside, branchless 7-band spectrum inside.
    float approx_d = abs(beam - center_off);
    float warp = 0.0;
    if (approx_d < 0.36 && beam_len > 0.001) {
        warp = 0.026 * (1.0 - 0.82 * m) * (noise(p * 2.1 + vec2(t * 0.25, -t * 0.18)) - 0.5) * 1.35;
        float fil_w = max(px * 1.35, 0.0010);
        float inv_fil2 = 1.0 / (fil_w * fil_w);
        float bw = mix(0.032, 0.006, m);
        float inv_bw2 = 1.0 / (bw * bw);
        float lock_beam_tint = m * 0.82 * (1.0 - 0.75 * breathe);
        vec3 lock_tint_col = mix(vec3(0.92, 0.96, 1.0), a_d, 0.48);
        float osc_amp = 0.015 * (1.0 - 0.85 * m);
        float soft_k = mix(0.38, 0.14, m) * (1.0 + 0.6 * flash);
        float sharp_k = 0.42 + 0.40 * ub + 0.5 * flash;
        float fine_k = 0.22 * (1.0 - 0.65 * m);
        float dark_scale = mix(1.0, 0.42, m);
        bool is_dark = dark_mix > 0.45;

        for (int i = 0; i < 7; i++) {
            float fi = float(i) - 3.0;
            float osc = osc_amp * sin(t + fi * 0.75 + along * 0.6);
            float d = beam + warp - (center_off + fi * spread + osc);

            vec3 spec = i == 0 ? vec3(1.00, 0.24, 0.32)
                      : i == 1 ? vec3(1.00, 0.56, 0.18)
                      : i == 2 ? vec3(0.98, 0.90, 0.26)
                      : i == 3 ? vec3(0.24, 0.94, 0.58)
                      : i == 4 ? vec3(0.20, 0.86, 1.00)
                      : i == 5 ? vec3(0.32, 0.54, 1.00)
                               : vec3(0.68, 0.36, 1.00);
            vec3 tinted_spec = mix(spec, mix(a_d, b_d, float(i) * (1.0 / 6.0)), 0.36);
            vec3 ray_col = mix(tinted_spec, lock_tint_col, lock_beam_tint);

            float d2_sq = d * d;
            float soft_band = fast_exp_neg(d2_sq * inv_bw2);
            float sharp_fil = fast_exp_neg(d2_sq * inv_fil2);
            float d2 = d - sin(along * 4.0 + t * 1.5 + fi) * px * 2.8;
            float fine_fil = fast_exp_neg((d2 * d2) * inv_fil2 * 1.18);

            // Equalizer: red/orange follow the bass, yellow/green/cyan the mids, blue/violet the
            // highs. With music the spectrum dims a little and each band lights up with its part.
            float band = i < 2 ? ab : (i < 5 ? am : ah);
            float eq = 1.0 - 0.45 * vis + 1.7 * vis * band;
            float energy = (soft_band * soft_k + sharp_fil * sharp_k + fine_fil * fine_k) * beam_len * eq;
            if (is_dark) {
                col += ray_col * energy * dark_scale;
            } else {
                col = mix(col, ray_col, clamp(energy * 0.55, 0.0, 0.80));
            }
        }
    }

    // Focused laser-sharp central beam on lock screen + soft accent halo.
    float d_main = beam + warp * 0.3 - center_off;
    float halo_w = mix(0.18, 0.060, m);
    float q = d_main / halo_w;
    float glow = fast_exp_neg(q * q) * beam_len;
    col += mix(accent_for_light(a_d), mix(a_d, b_d, 0.35), dark_mix) * glow * mix(0.10, 0.18, dark_mix) * (1.0 + 1.2 * al * (1.0 - 0.8 * m));
    float core_w = max(px * 1.5, 0.0011);
    float core_beam = fast_exp_neg((d_main * d_main) / (core_w * core_w)) * beam_len;
    col += mix(vec3(0.95, 0.98, 1.0), a_d, 0.30) * core_beam * (m * 0.68 + ub * 0.45);

    // Lock + music: every bass beat puffs lit smoke off the whole length of the beam; it drifts
    // out to both sides and thins away. The held bass leaves a faint haze, the light follows
    // the music level.
    if (m > 0.02 && abs(d_main) < 0.30 && beam_len > 0.001) {
        float ad = abs(d_main);
        float smoke = 0.0;
        for (int j = 0; j < 4; j++) {
            float age = j == 0 ? u_beats.x : (j == 1 ? u_beats.y : (j == 2 ? u_beats.z : u_beats.w));
            if (age > 2.6) continue;
            float front = age * 0.075;
            float w = 0.020 + 0.060 * age;
            float q2 = (ad - front) / w;
            // Seeded by the beat itself, not its slot: a new beat shifts the slots, and a slot seed
            // redrew every older puff (it looked like the smoke vanished and restarted).
            float beat_seed = mod(floor((u_time - age) * 8.0), 61.0) * 3.17;
            float puff = noise(vec2(along * 7.0 - age * 0.4 + beat_seed, ad * 22.0 - age * 2.2 + beat_seed * 0.71));
            smoke += fast_exp_neg(q2 * q2) * (0.55 + 1.2 * puff) * exp(-age * 0.95)
                   * smoothstep(0.0, 0.08, age);
        }
        float haze = 2.0 * ab * fast_exp_neg(ad / 0.030) * noise(vec2(along * 9.0 - u_time * 0.25, ad * 30.0));
        float amount = (smoke + 0.6 * haze) * audio_vis() * smoothstep(0.02, 0.6, m) * beam_len;
        vec3 smoke_col = mix(mix(vec3(0.80, 0.86, 1.0), a_d, 0.45), mix(a_d, b_d, 0.5), clamp(ad * 6.0, 0.0, 1.0));
        col += smoke_col * min(amount * 3.0, 2.2) * (0.25 + 1.6 * al);
    }

    // Lock: dust motes drifting through the beam, flaring in the colour of the band they cross.
    if (m > 0.02 && abs(d_main) < 0.16) {
        float cell = 0.045;
        float al_m = along + u_time * 0.006;
        float mid = floor(al_m / cell);
        float hm = hash12(vec2(mid, 41.3));
        if (hm > 0.35) {
            float my = (mid + 0.2 + 0.6 * fract(hm * 7.7)) * cell - u_time * 0.006;
            float mx = (hm - 0.5) * 0.22 + 0.05 * sin(u_time * (0.18 + 0.25 * fract(hm * 3.1)) + hm * 20.0);
            vec2 dm = vec2(beam - center_off - mx, along - my);
            float r_m = px * 1.25;
            float dot_m = fast_exp_neg(dot(dm, dm) / (r_m * r_m));
            float in_beam = mx / max(spread * 3.6 + 0.004, 0.001);
            float lit = fast_exp_neg(in_beam * in_beam);
            float hue = clamp(mx / max(spread * 7.0, 0.002) + 0.5, 0.0, 1.0);
            vec3 hue_col = 0.5 + 0.5 * cos(6.2831853 * (hue * 0.8 + vec3(0.0, 0.33, 0.67)));
            vec3 mote_col = mix(vec3(0.85, 0.90, 1.0), hue_col, lit * 0.85);
            col += mote_col * dot_m * (0.22 + 1.4 * lit) * smoothstep(0.02, 0.6, m) * beam_len;
        }
    }

    // O(1) cell-grid diamond optical glints drifting along the beam corridor (replaces 12-glint loop).
    float half_corridor = 3.2 * spread + 0.03;
    if (approx_d < half_corridor && beam_len > 0.001) {
        float cell_l = 0.19;
        float al_shift = along - t * 0.12;
        float cid = floor(al_shift / cell_l);
        float h = hash12(vec2(cid, 3.7));
        if (h > 0.30) {
            vec2 rnd = hash22(vec2(cid, 11.4));
            float gx = (rnd.x - 0.5) * 6.0 * spread;
            float gy = (cid + 0.18 + rnd.y * 0.64) * cell_l + t * 0.12;
            vec2 dp = vec2(beam - (center_off + gx), along - gy);
            float r_px = px * 1.35;
            float core = fast_exp_neg(dot(dp, dp) / (r_px * r_px));
            float cross_g = fast_exp_neg(abs(dp.x) / (px * 0.90) + abs(dp.y) / (px * 8.5))
                          + fast_exp_neg(abs(dp.y) / (px * 0.90) + abs(dp.x) / (px * 8.5));
            float tw = 0.5 + 0.5 * sin(u_time * (1.2 + h * 2.0) + cid * 2.7);
            float glint_gain = (1.0 - 0.35 * m + 0.55 * ub + 1.8 * ah * vis) * beam_len;
            col += mix(vec3(1.0), a_d, 0.20) * (core * 0.90 + cross_g * 0.30) * tw * glint_gain;
        }
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
