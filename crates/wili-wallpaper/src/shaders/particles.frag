// Particles: soft geometric bokeh shapes (circles, rings, rounded squares) drifting with
// depth parallax over a smooth gradient.
float sd_box(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time + u_phase * 4.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    vec3 c1 = mix(vec3(0.85, 0.89, 0.98), vec3(0.03, 0.06, 0.20), u_dark);
    vec3 c2 = mix(vec3(0.95, 0.88, 0.96), vec3(0.12, 0.05, 0.28), u_dark);
    vec3 col = mix(c1, c2, smoothstep(0.0, 1.0, uv.x * 0.7 + uv.y * 0.3));
    vec3 tint = mix(vec3(0.35, 0.45, 0.95), vec3(0.55, 0.70, 1.00), u_dark);
    for (int i = 0; i < 36; i++) {
        float fi = float(i + 1);
        float depth = 0.3 + 0.7 * hash12(vec2(fi, 2.2));
        float speed = 0.004 + 0.012 * depth;
        vec2 c = vec2(fract(hash12(vec2(fi, 4.4)) + t * speed * 0.6),
                      fract(hash12(vec2(fi, 6.6)) - t * speed));
        c += 0.02 * vec2(sin(t * 0.3 + fi), cos(t * 0.25 + fi * 1.3));
        vec2 p = vec2((uv.x - c.x) * aspect, uv.y - c.y);
        float rot = t * 0.1 * (hash12(vec2(fi, 9.9)) - 0.5) + fi;
        p = mat2(cos(rot), -sin(rot), sin(rot), cos(rot)) * p;
        float s = (0.012 + 0.045 * depth);
        float shape = hash12(vec2(fi, 7.7));
        float d;
        if (shape < 0.4) d = length(p) - s;
        else if (shape < 0.7) d = abs(length(p) - s) - s * 0.12;
        else d = sd_box(p, vec2(s), s * 0.35);
        float blur = 0.002 + 0.02 * (1.0 - depth);
        float a = (1.0 - smoothstep(-blur, blur, d)) * (0.10 + 0.22 * depth);
        col = mix(col, mix(tint, vec3(1.0), 0.3 + 0.4 * hash12(vec2(fi, 3.3))), a);
    }
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
