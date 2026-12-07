// Prism: crisp optical dispersion over dark/alabaster glass with 1 px bevel facets, 7 sharp
// spectral bands containing 1.3 px internal caustic filaments, and diamond pinpoint glints.
// Lock: the rainbow spectrum collapses smoothly into a single slender white-cyan optical beam.
// Unlock: an optical inhale flash refracts the beam back out into crisp separated spectral rays.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float px = px_unit();
    float m = smoother(u_lock);
    float ub = clamp(u_unlock, 0.0, 1.0);
    float t = u_time * 0.16 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.018 * ub) + 0.5;
    vec2 p = vec2(uv.x * aspect, uv.y);

    float lm = m * 0.90;
    float dark_mix = clamp(u_dark + lm * (1.0 - u_dark), 0.0, 1.0);
    vec3 bg_a = mix(vec3(0.94, 0.95, 0.99), vec3(0.014, 0.018, 0.045), dark_mix);
    vec3 bg_b = mix(vec3(0.88, 0.91, 0.98), vec3(0.032, 0.036, 0.085), dark_mix);
    vec3 col = mix(bg_a, bg_b, smoothstep(0.0, 1.0, uv.y));

    // Crisp 1.1 px architectural glass prism facet bevels across the backdrop.
    vec2 n_beam = normalize(vec2(1.0, 1.38));
    vec2 d_beam = vec2(n_beam.y, -n_beam.x);
    float beam = dot(p - vec2(0.22 * aspect, 0.0), n_beam);
    float along = dot(p - vec2(0.22 * aspect, 0.0), d_beam);

    float facet_a = abs(dot(p - vec2(0.32 * aspect, 0.42), normalize(vec2(1.0, -0.55))));
    float facet_b = abs(dot(p - vec2(0.68 * aspect, 0.55), normalize(vec2(0.45, 1.0))));
    float bevel_w = max(px * 1.15, 0.0008);
    float bevel = exp(-(facet_a * facet_a) / (bevel_w * bevel_w)) * 0.14
                + exp(-(facet_b * facet_b) / (bevel_w * bevel_w)) * 0.10;
    // Subtle dark/light glass plane shading across the main facet line.
    float side_a = smoothstep(-bevel_w * 2.0, bevel_w * 2.0, dot(p - vec2(0.32 * aspect, 0.42), normalize(vec2(1.0, -0.55))));
    col *= 1.0 + (side_a - 0.5) * mix(0.04, 0.18, dark_mix);
    col += mix(vec3(0.45, 0.55, 0.85), vec3(0.70, 0.82, 1.0), dark_mix) * bevel * (1.0 + 0.5 * ub);

    // Subtle organic glass-thickness distortion (calms to razor-straight on lock).
    float warp = 0.026 * (1.0 - 0.82 * m) * fbm4(p * 2.1 + vec2(t * 0.25, -t * 0.18));
    float center_off = mix(0.54, 0.72, m);
    // Dispersion spread collapses to 0 on lock; briefly widens on unlock breath.
    float spread = mix(0.044, 0.0012, m) * (1.0 + 0.14 * ub);
    float beam_len = smoothstep(1.38, 0.15, uv.y + 0.18 * uv.x);

    // 7 crisp spectral bands with sharp 1.3 px caustic filament cores.
    float fil_w = max(px * 1.35, 0.0010);
    for (int i = 0; i < 7; i++) {
        float fi = float(i) - 3.0;
        vec3 spec = i == 0 ? vec3(1.00, 0.22, 0.30)
                  : i == 1 ? vec3(1.00, 0.54, 0.16)
                  : i == 2 ? vec3(0.98, 0.92, 0.24)
                  : i == 3 ? vec3(0.24, 0.96, 0.56)
                  : i == 4 ? vec3(0.18, 0.86, 1.00)
                  : i == 5 ? vec3(0.28, 0.52, 1.00)
                           : vec3(0.66, 0.34, 1.00);
        // When collapsing into a single beam, tint converges toward pure optical white-cyan.
        vec3 ray_col = mix(spec, vec3(0.86, 0.95, 1.0), m * 0.82);

        float osc = 0.015 * (1.0 - 0.85 * m) * sin(t + fi * 0.75 + along * 0.6);
        float off = center_off + fi * spread + osc;
        float d = beam + warp - off;

        float bw = mix(0.032, 0.006, m);
        float soft_band = exp(-(d * d) / (bw * bw));
        float sharp_fil = exp(-(d * d) / (fil_w * fil_w));
        // Secondary fine interference harmonic offset by ~3 px.
        float d2 = d - sin(along * 4.0 + t * 1.5 + fi) * px * 2.8;
        float fine_fil = exp(-(d2 * d2) / (fil_w * fil_w * 0.85)) * (1.0 - 0.65 * m);

        float energy = (soft_band * mix(0.38, 0.14, m) + sharp_fil * (0.42 + 0.40 * ub) + fine_fil * 0.22) * beam_len;
        if (dark_mix > 0.45) {
            col += ray_col * energy * mix(1.0, 0.42, m);
        } else {
            col = mix(col, ray_col, clamp(energy * 0.55, 0.0, 0.80));
        }
    }

    // Focused laser-sharp central beam on lock screen + soft halo.
    float d_main = beam + warp * 0.3 - center_off;
    float halo_w = mix(0.16, 0.055, m);
    float glow = exp(-pow(d_main / halo_w, 2.0)) * beam_len;
    col += mix(vec3(0.45, 0.58, 0.95), vec3(0.34, 0.50, 0.90), dark_mix) * glow * mix(0.08, 0.14, dark_mix);
    if (m > 0.05 || ub > 0.01) {
        float core_w = max(px * 1.5, 0.0011);
        float core_beam = exp(-(d_main * d_main) / (core_w * core_w)) * beam_len;
        col += vec3(0.92, 0.97, 1.0) * core_beam * (m * 0.68 + ub * 0.45);
    }

    // Crisp 1-2 px diamond optical glints travelling along the beam.
    for (int i = 0; i < 12; i++) {
        float fi = float(i + 1);
        float a_pos = fract(hash12(vec2(fi, 2.0)) + t * (0.045 + 0.03 * hash12(vec2(fi, 4.0))));
        float band_j = (hash12(vec2(fi, 7.1)) - 0.5) * 6.0 * spread;
        vec2 c = vec2(0.22 * aspect, 0.0) + n_beam * (center_off + band_j) + d_beam * (a_pos - 0.5) * 2.3;
        vec2 dp = p - c;
        float r_px = px * 1.3;
        float core = exp(-dot(dp, dp) / (r_px * r_px));
        float cross_g = exp(-abs(dp.x) / (px * 0.85)) * exp(-abs(dp.y) / (px * 8.0))
                      + exp(-abs(dp.y) / (px * 0.85)) * exp(-abs(dp.x) / (px * 8.0));
        float tw = 0.5 + 0.5 * sin(u_time * (1.2 + hash12(vec2(fi, 9.3)) * 2.0) + fi);
        col += vec3(1.0) * (core * 0.85 + cross_g * 0.25) * tw * (1.0 - 0.35 * m + 0.55 * ub);
    }

    col = lock_readability(col, uv, aspect, m);
    gl_FragColor = finish(col);
}
