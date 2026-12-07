// OVI Aurora: FBM nebula, three luminous ribbons, 14 bokeh fireflies, lock-screen portal ring
// and unlock shockwave. Port of the CPU renderer used by the old shell.
void main() {
    float aspect = size.x / max(size.y, 1.0);
    float m = smoother(u_lock);
    float t = u_time * 0.22 + u_phase;
    float u = v_coords.x;
    float v = v_coords.y;
    float px = u * aspect;

    vec3 deep_dark = vec3(11.0, 18.0, 48.0) / 255.0;
    vec3 a_dark = vec3(47.0 / 255.0, 211.0 / 255.0, 1.0);
    vec3 b_dark = vec3(123.0 / 255.0, 92.0 / 255.0, 1.0);
    float lm = m * 0.86;
    vec3 c_deep = mix(mix(vec3(0.84, 0.89, 0.97), deep_dark, lm), deep_dark, u_dark);
    vec3 c_a = mix(mix(vec3(0.10, 0.68, 0.98), a_dark, lm), a_dark, u_dark);
    vec3 c_b = mix(mix(vec3(0.48, 0.36, 0.96), b_dark, lm), b_dark, u_dark);
    float light_blend = (1.0 - u_dark) * (1.0 - lm);

    vec3 col = mix(c_deep * 1.25, c_deep * 0.55, v);
    float neb = fbm4(vec2(u * aspect * 1.4 + t * 0.06, v * 1.4 - t * 0.04));
    float neb_gain = 0.22 + 0.12 * u_energy;
    col += mix(c_a, c_b, neb) * neb * neb * neb_gain;

    float ribbon_gain = 0.55 + 0.45 * u_energy;
    vec3 ab_mid = mix(c_a, c_b, 0.6);
    float dx_c = (u - 0.5) * 2.0;
    float bell = exp(-dx_c * dx_c * 2.4);
    float w[3];
    for (int i = 0; i < 3; i++) {
        float freq = i == 0 ? 1.35 : (i == 1 ? 1.90 : 1.10);
        float amp = i == 0 ? 0.11 : (i == 1 ? 0.07 : 0.14);
        float rph = i == 0 ? 0.0 : (i == 1 ? 2.1 : 4.0);
        float y0 = i == 0 ? 0.58 : (i == 1 ? 0.66 : 0.52);
        float width = i == 0 ? 0.060 : (i == 1 ? 0.040 : 0.090);
        float tm = i == 0 ? 1.00 : (i == 1 ? 0.80 : 1.25);
        float lock_off = i == 0 ? -0.18 : (i == 1 ? 0.17 : -0.02);
        float gain = i == 0 ? 0.75 : (i == 1 ? 0.55 : 0.45);
        float rt = t * tm;
        float n = fbm4(vec2(px * 1.6 + rt * 0.15, rph));
        float y_desk = y0 + amp * sin(px * freq + rt + rph) + 0.08 * (n - 0.5);
        float arch = lock_off < 0.0 ? -1.0 : 1.0;
        float y_lock = 0.54 + lock_off * (0.62 + 0.52 * bell) + arch * bell * 0.10
            + amp * 0.55 * sin(px * freq * 1.15 + rt * 1.1 + rph) + 0.05 * (n - 0.5);
        float ry = mix(y_desk, y_lock, m);
        float flow = 0.55 + 0.45 * sin(px * 2.3 - rt * 1.7 + rph * 3.0);
        float d = abs(v - ry);
        float cd = d / (width * 0.18);
        w[i] = (exp(-cd * cd) + exp(-d / width) * 0.35) * flow * gain * ribbon_gain;
    }
    if (light_blend > 0.5) {
        col += vec3(-c_a.r * w[0] * 0.18 + ab_mid.r * w[1] * 0.22 + c_b.r * w[2] * 0.20,
                    c_a.g * w[0] * 0.16 - ab_mid.g * w[1] * 0.12 - c_b.g * w[2] * 0.18,
                    c_a.b * w[0] * 0.18 + ab_mid.b * w[1] * 0.16 + c_b.b * w[2] * 0.18);
    } else {
        col += c_a * w[0] + ab_mid * w[1] + c_b * w[2];
    }

    if (m > 0.01) {
        vec2 ld2 = vec2(px - 0.5 * aspect, v - 0.55);
        float ld = length(ld2);
        float rd = abs(ld - mix(0.46, 0.255, m));
        float halo = exp(-pow(rd / 0.012, 2.0)) * 0.55 + exp(-rd / 0.055) * 0.22;
        float ang = atan(ld2.y, ld2.x);
        float shimmer = 0.55 + 0.45 * sin(ang * 2.0 - t * 2.4);
        float aura = exp(-ld * ld / 0.12) * 0.20;
        vec3 hc = mix(c_a, c_b, 0.5 + 0.5 * cos(ang + t * 1.4));
        col += hc * (halo * shimmer * 0.52 + aura) * m;
    }

    for (int i = 0; i < 14; i++) {
        float fi = float(i + 1);
        float hx = hash12(vec2(fi, 1.7));
        float hy = hash12(vec2(fi, 9.2));
        float speed = 0.015 + 0.02 * hash12(vec2(fi, 3.3));
        vec2 desk = vec2(hx * aspect, fract(hy - t * speed));
        float dir = mod(float(i), 2.0) < 0.5 ? 1.0 : -1.0;
        float ang = hx * 6.2831853 + t * (0.35 + speed * 9.0) * dir;
        float orb = 0.22 + hy * 0.26;
        vec2 lock = vec2(0.5 * aspect + cos(ang) * orb * 1.12, 0.55 + sin(ang) * orb * 0.82);
        vec2 c = mix(desk, lock, m);
        float r = (0.006 + 0.022 * hash12(vec2(fi, 5.1))) * mix(1.0, 1.12, m);
        float tw = 0.5 + 0.5 * sin(u_time * (0.6 + hash12(vec2(fi, 2.4))) + fi);
        float df = length(vec2(px, v) - c);
        if (df < r) {
            vec3 fc = mix(c_a, c_b, hash12(vec2(fi, 7.7)));
            col += fc * sstep(r, r * 0.2, df) * 0.18 * tw * mix(1.0, 1.25, m);
        }
    }

    if (u_burst > 0.001 && u_burst < 0.999) {
        float bd = length(vec2(px - 0.5 * aspect, v - 0.5));
        float brd = (bd - u_burst * 1.4) / 0.09;
        float ring = exp(-brd * brd) * (1.0 - u_burst) * 1.6;
        float flash = (1.0 - sstep(0.0, 0.6, u_burst)) * sstep(0.0, 0.15, u_burst) * 0.35;
        col += mix(c_b, vec3(1.0), 0.5) * ring + c_a * flash;
    }

    vec2 vd = vec2((u - 0.5) * aspect * 0.9, (v - 0.5) * 1.1);
    float vig = sstep(1.25, 0.35, length(vd));
    col *= mix(mix(0.55, 0.86, light_blend), 1.0, vig);
    gl_FragColor = finish(col);
}
