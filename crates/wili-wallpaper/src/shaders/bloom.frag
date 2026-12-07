// Bloom: soft colour fields drifting on slow Lissajous paths (mesh-gradient look).
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time + u_phase * 4.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.07 * m) + 0.5;
    float wx = uv.x + 0.05 * (noise(vec2(uv.x * 2.2 + t * 0.03, uv.y * 2.2)) - 0.5);
    float wy = uv.y + 0.05 * (noise(vec2(uv.x * 2.2 + 7.1, uv.y * 2.2 - t * 0.03)) - 0.5);
    vec3 acc = vec3(0.0);
    float wsum = 0.0;
    for (int i = 0; i < 5; i++) {
        vec3 cd = i == 0 ? vec3(0.49, 0.23, 0.93) : i == 1 ? vec3(0.13, 0.83, 0.93) : i == 2 ? vec3(0.93, 0.28, 0.60) : i == 3 ? vec3(0.23, 0.51, 0.96) : vec3(0.08, 0.72, 0.65);
        vec3 cl = i == 0 ? vec3(0.66, 0.52, 0.98) : i == 1 ? vec3(0.42, 0.82, 0.96) : i == 2 ? vec3(0.98, 0.58, 0.74) : i == 3 ? vec3(0.50, 0.68, 0.98) : vec3(0.98, 0.80, 0.55);
        float speed = i == 0 ? 0.071 : i == 1 ? 0.053 : i == 2 ? 0.047 : i == 3 ? 0.061 : 0.039;
        float ph = i == 0 ? 0.0 : i == 1 ? 1.7 : i == 2 ? 3.1 : i == 3 ? 4.4 : 5.6;
        float rad = i == 0 ? 0.42 : i == 1 ? 0.38 : i == 2 ? 0.34 : i == 3 ? 0.40 : 0.30;
        vec2 c = vec2(0.5 + 0.38 * sin(t * speed + ph), 0.5 + 0.34 * cos(t * speed * 1.31 + ph * 0.7));
        vec2 d = vec2((wx - c.x) * aspect, wy - c.y);
        float f = exp(-dot(d, d) / (rad * rad) * 2.2);
        wsum += f;
        acc += mix(cl, cd, u_dark) * f;
    }
    vec3 base = mix(vec3(0.93, 0.94, 0.98), vec3(0.035, 0.045, 0.10), u_dark);
    vec3 dark_col = base + (vec3(1.0) - exp(-acc * 1.15)) * 0.92;
    vec3 light_col = mix(base, acc / (wsum + 1e-4), (1.0 - exp(-wsum * 1.8)) * 0.9);
    vec3 col = mix(light_col, dark_col, u_dark);
    if (u_burst > 0.001 && u_burst < 0.999) {
        float r = length(vec2((uv.x - 0.5) * aspect, uv.y - 0.5));
        float f = u_burst * 1.25;
        col += exp(-(r - f) * (r - f) * 180.0) * (1.0 - u_burst) * 0.55;
    }
    float vy = abs(uv.y - 0.5) * 2.0;
    col *= (1.0 - 0.22 * vy * vy * vy) * (1.0 - 0.38 * m);
    gl_FragColor = finish(col);
}
