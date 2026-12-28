// Horizon: orbital planet limb glowing beneath a razor-sharp multi-layer 1-2 px starfield,
// thin intense 1.5 px atmospheric scattering rim and delicate terminator cloud wisps, tinted by u_accent.
// Lock: orbital sunset — the bright limb flare rotates and cools into a deep twilight ember,
// the horizon lowers slightly, and crisp stars shine clearly behind the lock clock.
// Unlock: orbital sunrise breath — a sharp dawn diamond-ring gleam ignites along the rim.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float ab = audio_bass();
    float am = audio_mid();
    float ah = audio_high();
    float t = u_time + u_phase * 3.0;
    float al = audio_level();
    float vis = audio_vis();
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.020 * ub) + 0.5;

    float lm = m * 0.92;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    vec3 a_d = accent_hi();
    vec3 b_d = accent_pos();

    vec3 space_d = accent_deep(vec3(0.008, 0.012, 0.032), 0.38);
    vec3 space_l = accent_light_bg(vec3(0.78, 0.85, 0.96), 0.68);
    vec3 col = mix(space_l, space_d, dark_mix);

    vec3 atm_in_day = mix(accent_for_light(a_d), a_d, dark_mix);
    vec3 atm_out_day = mix(accent_for_light(b_d), b_d, dark_mix);
    // Sunset palette on lock: warm deep dusk ember harmonized with u_accent.
    vec3 atm_in_sunset = mix(vec3(0.92, 0.44, 0.24), a_d, 0.38);
    vec3 atm_out_sunset = mix(vec3(0.28, 0.16, 0.50), b_d * 0.65, 0.45);
    vec3 atm_in = mix(atm_in_day, atm_in_sunset, m * 0.78);
    vec3 atm_out = mix(atm_out_day, atm_out_sunset, m * 0.70);

    float px_c = (uv.x - 0.5) * aspect;
    float cy = mix(2.14, 2.23, m) - ub * 0.032;
    float radius = 1.45;
    float d = length(vec2(px_c, uv.y - cy)) - radius;
    // We stand on the planet as it turns: the sky (stars, Milky Way) slowly wheels around the
    // planet's axis. The bass speeds the turning up (its clock never jumps).
    float spin = t * 0.006 + u_bass_time * 0.05;
    float cs = cos(spin);
    float sn = sin(spin);
    vec2 sky_rel = vec2(px_c, uv.y - cy);
    sky_rel = vec2(sky_rel.x * cs - sky_rel.y * sn, sky_rel.x * sn + sky_rel.y * cs);
    vec2 sky_uv = vec2(sky_rel.x / aspect + 0.5, sky_rel.y + cy);
    float sky_x = sky_rel.x;

    // Fine Milky Way dust band across the upper sky (single noise + smooth swell).
    float band_dist = abs(sky_uv.y - 0.32 - 0.14 * sky_x);
    if (d > -0.02 && band_dist < 0.70) {
        float neb = noise(vec2(sky_x * 1.9 + t * 0.005, sky_uv.y * 2.8 - t * 0.003))
                  * (0.72 + 0.28 * sin(sky_x * 5.2 - sky_uv.y * 4.0));
        // Fades fully to zero before the cut (a hard edge showed as a line in the dark sky).
        float band = fast_exp_neg(band_dist * 6.5) * neb * smoothstep(0.70, 0.40, band_dist);
        col += band * atm_out * mix(0.09, 0.22, dark_mix) * (1.0 - 0.35 * m) * (1.0 + 0.30 * am);
    }

    // Two layers of crisp 1..2 px stars above the planetary limb (fast, dense starfield).
    if (dark_mix > 0.06 && d > -px * 2.0) {
        float above_limb = smoothstep(-px * 1.5, px * 2.0, d);
        float s1 = star_layer(sky_uv, aspect, 28.0, 0.932, u_time, 1.1, px);
        float s2 = star_layer(sky_uv, aspect, 68.0, 0.958, u_time * 1.25, 4.9, px);
        float s_sum = s1 * 0.95 + s2 * 0.62;
        if (s_sum > 0.001) {
            float h_tint = hash12(floor(sky_uv * 110.0));
            vec3 st_col = h_tint < 0.33 ? mix(vec3(0.78, 0.88, 1.0), a_d, 0.28)
                        : h_tint < 0.66 ? vec3(1.0, 0.98, 0.94)
                                        : vec3(1.0, 0.88, 0.74);
            col += st_col * s_sum * dark_mix * above_limb * (0.85 + 0.35 * m + 1.2 * ah);
        }
    }

    // Planet night-side body with razor-sharp 1.2 px limb edge and delicate high-altitude cloud wisps.
    float planet_mask = 1.0 - smoothstep(-px * 1.2, px * 1.2, d);
    if (planet_mask > 0.001) {
        vec3 lit = mix(mix(vec3(0.28, 0.44, 0.74), accent_for_light(a_d), 0.40), accent_deep(vec3(0.014, 0.030, 0.075), 0.52), dark_mix);
        float depth = clamp(-d * 3.4, 0.0, 1.0);
        // The bass speeds the cloud wisps along (no jumps); the mids brighten them.
        float clouds = noise(vec2(px_c * 6.5 + t * 0.012 + u_bass_time * 0.30, (-d) * 26.0)) * fast_exp_neg(max(-d, 0.0) * 14.0);
        vec3 body = mix(lit * 1.55, lit * 0.42, depth) + atm_in * clouds * 0.14 * (1.0 - 0.5 * m) * (1.0 + 2.2 * am);
        col = mix(col, body, planet_mask);
    }

    // Razor-sharp 1.5 px atmospheric scattering rim + layered ozone halo.
    if (d > -0.18 && d < 1.2) {
        float breathe = 0.88 + 0.12 * sin(t * 0.25);
        float rim_w = max(px * 1.55, 0.0011);
        float ad = abs(d);
        float crisp_rim = fast_exp_neg((d * d) / (rim_w * rim_w));
        float inner_rim = fast_exp_neg(ad * 95.0) * 0.45;
        float halo = d > 0.0 ? fast_exp_neg(d * mix(9.5, 14.0, m) / (1.0 + 0.8 * al)) * smoothstep(1.2, 0.5, d) : fast_exp_neg(-d * 42.0) * 0.55;

        float sun_x = mix(0.28 + 0.18 * sin(t * 0.04), -0.62, m);
        float side = 0.5 + 0.5 * tanh_((px_c - sun_x) * 1.55);
        vec3 rim_col = mix(atm_out, atm_in, side);
        float rim_gain = mix(1.0, 0.58, m) * (1.0 + 0.42 * ub + 0.9 * al) * breathe;
        // Bass beats flare along the limb, running both ways from under the sun.
        float flare = 0.0;
        for (int j = 0; j < 4; j++) {
            float age = j == 0 ? u_beats.x : (j == 1 ? u_beats.y : (j == 2 ? u_beats.z : u_beats.w));
            if (age > 2.0) continue;
            float q = (abs(px_c - sun_x) - age * 1.1) / (0.07 + 0.10 * age);
            flare += fast_exp_neg(q * q) * exp(-age * 1.4) * smoothstep(0.0, 0.05, age);
        }
        flare *= vis;
        col += rim_col * (crisp_rim * 0.95 + inner_rim * 0.55 + halo * 0.42) * rim_gain;
        col += mix(rim_col, vec3(1.0), 0.45) * (crisp_rim * 1.3 + inner_rim * 0.9 + halo * 0.55) * flare;

        float spec_w = max(px * 1.15, 0.0008);
        float crest_spec = fast_exp_neg((d * d) / (spec_w * spec_w)) * smoothstep(0.35, 0.95, side);
        col += mix(mix(vec3(0.95, 0.99, 1.0), a_d, 0.22), vec3(1.0, 0.78, 0.52), m)
             * crest_spec * (0.55 * (1.0 - 0.45 * m) + 0.60 * ub);
    }

    // Orbital sunrise diamond-ring flare along the top center of the limb during unlock breath.
    if (ub > 0.001) {
        vec2 flare_p = vec2(px_c - 0.12 * (1.0 - u_burst), uv.y - (cy - radius));
        float fd = length(flare_p);
        float diamond = fast_exp_neg(fd * 14.0) * 0.45
                      + fast_exp_neg(abs(flare_p.y) / (px * 2.2) + abs(flare_p.x) * 5.0) * 0.55;
        col += mix(vec3(0.88, 0.96, 1.0), a_d, 0.30) * diamond * ub;
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
