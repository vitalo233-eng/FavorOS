// Hills: rolling smooth hills with soft atmospheric depth and a slow drifting light.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.05 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    vec3 sky_top = mix(vec3(0.53, 0.70, 0.93), vec3(0.04, 0.06, 0.16), u_dark);
    vec3 sky_bot = mix(vec3(0.97, 0.86, 0.76), vec3(0.32, 0.20, 0.38), u_dark);
    vec3 col = mix(sky_top, sky_bot, smoothstep(0.0, 0.65, uv.y));
    float lx = 0.30 + 0.25 * sin(t * 0.5);
    col += mix(vec3(1.0, 0.90, 0.75), vec3(0.75, 0.70, 1.0), u_dark)
         * exp(-length(vec2((uv.x - lx) * aspect, uv.y - 0.45)) * 3.0) * 0.35;
    for (int i = 0; i < 6; i++) {
        float fi = float(i);
        float k = fi / 5.0;
        float x = uv.x * aspect;
        float h = 0.42 + k * 0.10 + 0.06 * sin(x * (1.0 + k * 0.7) + fi * 2.3 + t * (0.3 + k * 0.2))
                + 0.025 * sin(x * (2.6 + k) - fi + t * 0.4);
        vec3 near_d = vec3(0.10, 0.08, 0.20);
        vec3 far_d = vec3(0.30, 0.22, 0.42);
        vec3 near_l = vec3(0.30, 0.52, 0.40);
        vec3 far_l = vec3(0.70, 0.78, 0.86);
        vec3 hill = mix(mix(far_l, near_l, k), mix(far_d, near_d, k), u_dark);
        // Light from the drifting sun on the hill tops.
        float lit = exp(-max(uv.y - h, 0.0) * 18.0) * (0.25 - 0.15 * k);
        float cover = smoothstep(h - 0.0025, h + 0.0025, uv.y);
        vec3 shaded = hill * (0.85 + 0.25 * (1.0 - smoothstep(h, h + 0.4, uv.y))) + lit;
        col = mix(col, shaded, cover);
    }
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
