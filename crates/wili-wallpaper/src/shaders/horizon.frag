// Horizon: a planet rim glowing at the bottom of a starfield.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time + u_phase * 4.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.07 * m) + 0.5;
    vec3 space = mix(vec3(0.80, 0.86, 0.97), vec3(0.01, 0.015, 0.04), u_dark);
    vec3 atm_in = mix(vec3(0.10, 0.55, 0.95), vec3(0.30, 0.78, 1.00), u_dark);
    vec3 atm_out = mix(vec3(0.55, 0.45, 1.00), vec3(0.25, 0.30, 0.95), u_dark);
    vec3 col = space;
    float px = (uv.x - 0.5) * aspect;
    float d = length(vec2(px, uv.y - 2.15)) - 1.45;
    float neb = fbm4(vec2(px * 1.6 + t * 0.006, uv.y * 2.4 - t * 0.004));
    col += exp(-abs(uv.y - 0.35 - 0.15 * px) * 6.0) * neb * atm_out * mix(0.10, 0.22, u_dark);
    if (u_dark > 0.5 && d > 0.0) {
        vec2 g = floor(vec2(uv.x * 90.0, uv.y * 50.0));
        float h = hash12(g);
        if (h > 0.965) {
            vec2 f = fract(vec2(uv.x * 90.0, uv.y * 50.0)) - 0.5;
            float tw = 0.55 + 0.45 * sin(t * (0.6 + h * 2.0) + h * 40.0);
            col += exp(-dot(f, f) * 40.0) * tw * 0.85;
        }
    }
    if (d < 0.0) {
        vec3 lit = mix(vec3(0.30, 0.45, 0.75), vec3(0.02, 0.05, 0.10), u_dark);
        col = mix(lit * 1.6, lit * 0.5, min(-d * 3.0, 1.0));
    }
    float breathe = 0.85 + 0.15 * sin(t * 0.25);
    float rim = exp(-abs(d) * 140.0);
    float halo = d > 0.0 ? exp(-d * 9.0) : exp(d * 40.0) * 0.6;
    float side = 0.5 + 0.5 * tanh_(px * 1.4 + sin(t * 0.03) * 0.5);
    col += mix(atm_out, atm_in, side) * (rim * 0.9 + halo * 0.45) * breathe;
    if (u_burst > 0.001 && u_burst < 0.999) {
        float r = length(vec2(px, uv.y - 0.5));
        float f = u_burst * 1.25;
        col += exp(-(r - f) * (r - f) * 180.0) * (1.0 - u_burst) * 0.55;
    }
    float vy = abs(uv.y - 0.5) * 2.0;
    col *= (1.0 - 0.22 * vy * vy * vy) * (1.0 - 0.38 * m);
    gl_FragColor = finish(col);
}
