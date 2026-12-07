// Petals: curved translucent glass blades fanning around an off-screen centre, slowly turning.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.04 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    vec2 c = vec2(0.5 * aspect, 1.25);
    vec2 p = vec2(uv.x * aspect, uv.y) - c;
    float r = length(p);
    float a = atan(p.y, p.x);
    vec3 bg = mix(vec3(0.96, 0.93, 0.98), vec3(0.03, 0.02, 0.08), u_dark);
    vec3 col = bg;
    for (int i = 0; i < 9; i++) {
        float fi = float(i);
        float k = fi / 8.0;
        float centre = -1.5708 + (k - 0.5) * 2.2 + 0.06 * sin(t * 3.0 + fi);
        // Blades curve with radius.
        float ang = a - centre - 0.35 * (r - 0.6) + t * 0.6;
        float wv = 0.16 + 0.05 * sin(fi * 1.3);
        float blade = smoothstep(wv, wv - 0.02, abs(sin(ang * 0.5) * 2.0));
        float fade = smoothstep(0.25, 0.55, r) * smoothstep(1.9, 1.2, r);
        vec3 cd = mix(vec3(0.95, 0.30, 0.55), vec3(0.30, 0.45, 1.00), k);
        vec3 cl = mix(vec3(1.00, 0.55, 0.65), vec3(0.50, 0.65, 1.00), k);
        vec3 tint = mix(cl, cd, u_dark);
        float edge_light = exp(-pow((abs(sin(ang * 0.5) * 2.0) - wv) / 0.02, 2.0));
        col = mix(col, tint * (0.7 + 0.5 * (1.0 - r / 1.9)), blade * fade * 0.45);
        col += vec3(1.0) * edge_light * fade * 0.12;
    }
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
