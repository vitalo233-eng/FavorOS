// Dunes: layered ridges under a warm sky (night palette in dark mode).
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time + u_phase * 4.0;
    vec2 uv = (v_coords - 0.5) * (1.0 - 0.07 * m) + 0.5;
    vec3 sky_top = mix(vec3(0.55, 0.68, 0.92), vec3(0.03, 0.04, 0.11), u_dark);
    vec3 sky_low = mix(vec3(0.99, 0.80, 0.66), vec3(0.20, 0.13, 0.30), u_dark);
    vec3 sun = mix(vec3(1.0, 0.95, 0.82), vec3(0.80, 0.78, 0.95), u_dark);
    float st = clamp(uv.y / 0.55, 0.0, 1.0);
    vec3 col = mix(sky_top, sky_low, st * st);
    vec2 sd = vec2((uv.x - 0.68) * aspect, uv.y - 0.33);
    float sd2 = dot(sd, sd);
    float disc = sstep(0.0036, 0.0030, sd2);
    float glow = exp(-sd2 * 26.0);
    col += sun * (glow * mix(0.45, 0.30, u_dark) + disc * mix(0.75, 0.55, u_dark));
    for (int i = 0; i < 5; i++) {
        float base = i == 0 ? 0.50 : i == 1 ? 0.58 : i == 2 ? 0.67 : i == 3 ? 0.77 : 0.88;
        float amp = i == 0 ? 0.045 : i == 1 ? 0.065 : i == 2 ? 0.075 : i == 3 ? 0.085 : 0.090;
        float freq = i == 0 ? 3.1 : i == 1 ? 4.3 : i == 2 ? 2.7 : i == 3 ? 3.7 : 2.3;
        float speed = i == 0 ? 0.020 : i == 1 ? -0.028 : i == 2 ? 0.034 : i == 3 ? -0.041 : 0.050;
        vec3 cd = i == 0 ? vec3(0.30, 0.20, 0.42) : i == 1 ? vec3(0.24, 0.15, 0.36) : i == 2 ? vec3(0.17, 0.11, 0.28) : i == 3 ? vec3(0.11, 0.07, 0.20) : vec3(0.06, 0.04, 0.12);
        vec3 cl = i == 0 ? vec3(0.93, 0.66, 0.60) : i == 1 ? vec3(0.89, 0.55, 0.50) : i == 2 ? vec3(0.80, 0.44, 0.42) : i == 3 ? vec3(0.64, 0.32, 0.36) : vec3(0.45, 0.21, 0.28);
        float x = uv.x * freq + t * speed + float(i) * 1.7;
        float ridge = base + amp * (sin(x) * 0.7 + sin(x * 2.3 + 1.3) * 0.3);
        float cover = sstep(ridge - 0.004, ridge + 0.004, uv.y);
        float crest = exp(-max(uv.y - ridge, 0.0) * 60.0) * 0.18;
        col = mix(col, mix(cl, cd, u_dark) + crest * sun, cover);
    }
    if (u_burst > 0.001 && u_burst < 0.999) {
        float r = length(vec2((uv.x - 0.5) * aspect, uv.y - 0.5));
        float f = u_burst * 1.25;
        col += exp(-(r - f) * (r - f) * 180.0) * (1.0 - u_burst) * 0.55;
    }
    float vy = abs(uv.y - 0.5) * 2.0;
    col *= (1.0 - 0.22 * vy * vy * vy) * (1.0 - 0.38 * m);
    gl_FragColor = finish(col);
}
