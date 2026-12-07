// Prism: soft refracted light bands and caustic shimmer over a dark glass background.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.15 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    vec2 p = vec2(uv.x * aspect, uv.y);
    vec3 bg = mix(vec3(0.94, 0.95, 0.99), vec3(0.02, 0.02, 0.05), u_dark);
    vec3 col = bg;
    // Diagonal beam split into spectral bands.
    float beam = dot(p - vec2(0.2 * aspect, 0.0), normalize(vec2(1.0, 1.4)));
    float warp = 0.03 * fbm4(p * 2.0 + vec2(t * 0.3, -t * 0.2));
    for (int i = 0; i < 6; i++) {
        float fi = float(i);
        vec3 spec = i == 0 ? vec3(1.0, 0.25, 0.30) : i == 1 ? vec3(1.0, 0.60, 0.20) : i == 2 ? vec3(0.95, 0.95, 0.30)
                  : i == 3 ? vec3(0.30, 0.95, 0.55) : i == 4 ? vec3(0.25, 0.60, 1.00) : vec3(0.60, 0.35, 1.00);
        float off = 0.42 + fi * 0.045 + 0.02 * sin(t + fi * 0.7);
        float d = beam + warp - off;
        float band = exp(-d * d / 0.0018) * smoothstep(1.3, 0.2, uv.y + 0.2 * uv.x);
        // Additive light on dark glass, tinted mix on the light background.
        col = mix(col + spec * band * 0.45, mix(col, spec, band * 0.35), 1.0 - u_dark);
    }
    // Caustic shimmer near the beam.
    float n = fbm4(p * 6.0 + vec2(t, t * 0.7));
    float caustic = smoothstep(0.62, 0.70, n) * exp(-pow((beam - 0.55) / 0.22, 2.0));
    col += mix(vec3(0.45, 0.55, 0.95), vec3(0.70, 0.85, 1.0), u_dark) * caustic * mix(0.10, 0.16, u_dark);
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
