// Folds: stacked translucent gradient sheets crossing the screen diagonally; each sheet is lit
// at its edge and falls into shadow, giving soft paper-like folds that slowly breathe.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.10 + u_phase * 2.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.06 * m) + 0.5;
    float x = uv.x * aspect;
    vec3 col = mix(vec3(0.99, 0.93, 0.88), vec3(0.05, 0.03, 0.12), u_dark);
    for (int i = 0; i < 8; i++) {
        float fi = float(i);
        float k = fi / 7.0;
        // Palette walks from warm coral to violet to deep blue.
        vec3 cd = k < 0.5 ? mix(vec3(0.98, 0.42, 0.42), vec3(0.62, 0.30, 0.92), k * 2.0)
                          : mix(vec3(0.62, 0.30, 0.92), vec3(0.18, 0.28, 0.85), (k - 0.5) * 2.0);
        vec3 cl = k < 0.5 ? mix(vec3(1.00, 0.70, 0.62), vec3(0.82, 0.66, 1.00), k * 2.0)
                          : mix(vec3(0.82, 0.66, 1.00), vec3(0.58, 0.70, 1.00), (k - 0.5) * 2.0);
        vec3 sheet = mix(cl, cd, u_dark);
        float edge = -0.10 + fi * 0.15 + 0.18 * (x / aspect)
                   + 0.06 * sin(x * (1.1 + k * 0.5) + t * (1.0 + 0.4 * k) + fi * 1.9)
                   + 0.02 * sin(x * 3.3 - t * 0.7 + fi);
        float inside = smoothstep(edge - 0.0025, edge + 0.0025, uv.y);
        float depth = clamp((uv.y - edge) / 0.16, 0.0, 1.0);
        vec3 lit = sheet * (1.10 - 0.45 * depth);
        col = mix(col, lit, inside);
        // Thin highlight on the fold and a soft shadow cast onto the sheet below.
        col += vec3(1.0) * exp(-pow((uv.y - edge) / 0.0035, 2.0)) * 0.18;
        col *= 1.0 - (1.0 - inside) * exp(-max(edge - uv.y, 0.0) * 30.0) * 0.12 * u_dark;
    }
    col *= 1.0 - 0.35 * m;
    gl_FragColor = finish(col);
}
