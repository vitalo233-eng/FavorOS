// Horizon: orbital planet limb glowing beneath a razor-sharp multi-layer 1-2 px starfield,
// thin intense 1.5 px atmospheric scattering rim and delicate terminator cloud wisps.
// Lock: orbital sunset — the bright cyan limb flare rotates and cools into a deep twilight ember,
// the horizon lowers slightly, and crisp stars shine clearly behind the lock clock.
// Unlock: orbital sunrise breath — a sharp silver-cyan dawn diamond-ring gleam ignites along the rim.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time + u_phase * 3.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.020 * ub) + 0.5;

    float lm = m * 0.92;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);

    vec3 space_d = vec3(0.008, 0.012, 0.032);
    vec3 space_l = vec3(0.76, 0.84, 0.96);
    vec3 col = mix(space_l, space_d, dark_mix);

    vec3 atm_in_day = mix(vec3(0.10, 0.55, 0.96), vec3(0.28, 0.82, 1.00), dark_mix);
    vec3 atm_out_day = mix(vec3(0.54, 0.42, 0.98), vec3(0.24, 0.34, 0.98), dark_mix);
    // Sunset palette on lock: warm deep amber-indigo dusk ember.
    vec3 atm_in_sunset = vec3(0.92, 0.42, 0.22);
    vec3 atm_out_sunset = vec3(0.28, 0.16, 0.52);
    vec3 atm_in = mix(atm_in_day, atm_in_sunset, m * 0.82);
    vec3 atm_out = mix(atm_out_day, atm_out_sunset, m * 0.72);

    float px_c = (uv.x - 0.5) * aspect;
    // Planet horizon dips gently downward on sunset lock, swells subtly upward on sunrise breath.
    float cy = mix(2.14, 2.23, m) - ub * 0.032;
    float radius = 1.45;
    float d = length(vec2(px_c, uv.y - cy)) - radius;

    // Fine Milky Way dust band across the upper sky.
    float neb = fbm4(vec2(px_c * 1.7 + t * 0.005, uv.y * 2.5 - t * 0.003));
    float dust_hi = noise(vec2(px_c * 11.0, uv.y * 14.0));
    float band = exp(-abs(uv.y - 0.32 - 0.14 * px_c) * 6.5) * (neb * 0.78 + dust_hi * 0.22);
    col += band * atm_out * mix(0.09, 0.22, dark_mix) * (1.0 - 0.35 * m);

    // Three layers of crisp 1..2 px stars above the planetary limb.
    if (dark_mix > 0.06 && d > -px * 2.0) {
        float above_limb = smoothstep(-px * 1.5, px * 2.0, d);
        float s1 = star_layer(uv, aspect, 26.0, 0.935, u_time, 1.1, px);
        float s2 = star_layer(uv, aspect, 58.0, 0.962, u_time * 1.25, 4.9, px);
        float s3 = star_layer(uv, aspect, 115.0, 0.978, u_time * 0.8, 9.7, px);
        float h_tint = hash12(floor(uv * 110.0));
        vec3 st_col = h_tint < 0.33 ? vec3(0.76, 0.88, 1.0)
                    : h_tint < 0.66 ? vec3(1.0, 0.98, 0.94)
                                    : vec3(1.0, 0.88, 0.72);
        col += st_col * (s1 * 0.92 + s2 * 0.58 + s3 * 0.32) * dark_mix * above_limb * (0.85 + 0.35 * m);
    }

    // Planet night-side body with razor-sharp 1.2 px limb edge and delicate high-altitude cloud wisps.
    float planet_mask = 1.0 - smoothstep(-px * 1.2, px * 1.2, d);
    if (planet_mask > 0.001) {
        vec3 lit = mix(vec3(0.28, 0.44, 0.74), vec3(0.014, 0.032, 0.078), dark_mix);
        float depth = clamp(-d * 3.4, 0.0, 1.0);
        float clouds = fbm4(vec2(px_c * 6.5 + t * 0.012, (-d) * 26.0)) * exp(-max(-d, 0.0) * 14.0);
        vec3 body = mix(lit * 1.55, lit * 0.42, depth) + atm_in * clouds * 0.14 * (1.0 - 0.5 * m);
        col = mix(col, body, planet_mask);
    }

    // Razor-sharp 1.5 px atmospheric scattering rim + layered ozone halo.
    float breathe = 0.88 + 0.12 * sin(t * 0.25);
    float rim_w = max(px * 1.55, 0.0011);
    float crisp_rim = exp(-(d * d) / (rim_w * rim_w));
    float inner_rim = exp(-abs(d) * 95.0) * 0.45;
    float halo = d > 0.0 ? exp(-d * mix(9.5, 14.0, m)) : exp(d * 42.0) * 0.55;

    // Orbital sun position shifts across the limb during sunset lock, and gleams at center on sunrise unlock.
    float sun_x = mix(0.28 + 0.18 * sin(t * 0.04), -0.62, m);
    float side = 0.5 + 0.5 * tanh_((px_c - sun_x) * 1.55);
    vec3 rim_col = mix(atm_out, atm_in, side);
    float rim_gain = mix(1.0, 0.58, m) * (1.0 + 0.42 * ub) * breathe;
    col += rim_col * (crisp_rim * 0.95 + inner_rim * 0.55 + halo * 0.42) * rim_gain;
    // Pure white-cyan specular edge right on the lit limb crest (<= 1.2 px).
    float spec_w = max(px * 1.15, 0.0008);
    float crest_spec = exp(-(d * d) / (spec_w * spec_w)) * smoothstep(0.35, 0.95, side);
    col += mix(vec3(0.94, 0.99, 1.0), vec3(1.0, 0.78, 0.52), m) * crest_spec * (0.55 * (1.0 - 0.45 * m) + 0.60 * ub);

    // Orbital sunrise diamond-ring flare along the top center of the limb during unlock breath.
    if (ub > 0.001) {
        vec2 flare_p = vec2(px_c - 0.12 * (1.0 - u_burst), uv.y - (cy - radius));
        float fd = length(flare_p);
        float diamond = exp(-fd * 14.0) * 0.45 + exp(-abs(flare_p.y) / (px * 2.2)) * exp(-abs(flare_p.x) * 5.0) * 0.55;
        col += vec3(0.86, 0.96, 1.0) * diamond * ub;
    }

    float vy = abs(uv.y - 0.5) * 2.0;
    col *= 1.0 - 0.20 * vy * vy * vy;
    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
