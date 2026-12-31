//! The programs of the video card. A raw frame first becomes `planes`: one texel for a block of
//! two by two pixels, with red, both greens and blue, black taken away, one is full.

const HEAD: &str = "#version 300 es
precision highp float; precision highp int; precision highp usampler2D; precision highp sampler2D;
out vec4 o;
";

/// Bytes of the sensor to planes.
const PLANES: &str = "
uniform usampler2D raw; uniform int bits; uniform int packed_; uniform ivec2 red; uniform float black;
// Four bytes lie in a texel.
uint b(int x, int y) { return texelFetch(raw, ivec2(x >> 2, y), 0)[x & 3]; }
float px(ivec2 p) {
    uint v;
    if (packed_ == 0) v = bits == 8 ? b(p.x, p.y) : b(p.x * 2, p.y) | b(p.x * 2 + 1, p.y) << 8;
    else if (bits == 10) { int g = p.x / 4 * 5, i = p.x % 4; v = b(g + i, p.y) << 2 | (b(g + 4, p.y) >> uint(i * 2) & 3u); }
    else if (bits == 12) { int g = p.x / 2 * 3, i = p.x % 2; v = b(g + i, p.y) << 4 | (b(g + 2, p.y) >> uint(i * 4) & 15u); }
    else { int g = p.x / 4 * 7, i = p.x % 4;
        uint low = b(g + 4, p.y) | b(g + 5, p.y) << 8 | b(g + 6, p.y) << 16;
        v = b(g + i, p.y) << 6 | (low >> uint(i * 6) & 63u); }
    return (float(v) / float((1 << bits) - 1) - black) / (1.0 - black);
}
// Two neighbours of ten packed bits, the first of them at an even place: two reads and not four.
vec2 two(int x, int y) {
    int g = x / 4 * 5, i = x & 3, n = g + i, w = n >> 2;
    uvec4 s = texelFetch(raw, ivec2(w, y), 0), t = texelFetch(raw, ivec2((g + 4) >> 2, y), 0);
    uint low = t[(g + 4) & 3] >> uint(i * 2);
    uint second = (n + 1) >> 2 == w ? s[(n + 1) & 3] : t[(n + 1) & 3];
    vec2 v = vec2(uvec2(s[n & 3] << 2 | (low & 3u), second << 2 | (low >> 2 & 3u)));
    return (v / 1023.0 - black) / (1.0 - black);
}
void main() {
    ivec2 q = ivec2(gl_FragCoord.xy) * 2;
    ivec2 other = 1 - red;
    if (packed_ == 1 && bits == 10) {
        vec2 a = two(q.x, q.y + red.y), c = two(q.x, q.y + other.y);
        o = vec4(a[red.x], a[other.x], c[red.x], c[other.x]);
        return;
    }
    // The green of the red row, then that of the blue row.
    o = vec4(px(q + red), px(q + ivec2(other.x, red.y)), px(q + ivec2(red.x, other.y)), px(q + other));
}";

/// A picture the chip finished back to planes: its brightness and colour to the light of the sensor
/// before the white balance. `curve` holds the light behind every byte.
const MADE: &str = "
uniform sampler2D bright, colour, curve; uniform vec2 white;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    // The mean of four pixels in one read.
    float y = textureLod(bright, vec2(p * 2 + 1) / vec2(textureSize(bright, 0)), 0.0).r;
    vec2 c = texelFetch(colour, p, 0).rg - 128.0 / 255.0;
    vec3 v = clamp(vec3(y + 1.402 * c.g, y - 0.344136 * c.r - 0.714136 * c.g, y + 1.772 * c.r), 0.0, 1.0);
    vec2 at = vec2(0.5 / 256.0, 0.5);
    float r = textureLod(curve, at + vec2(v.r * 255.0 / 256.0, 0.0), 0.0).r, g = textureLod(curve, at + vec2(v.g * 255.0 / 256.0, 0.0), 0.0).r, b = textureLod(curve, at + vec2(v.b * 255.0 / 256.0, 0.0), 0.0).r;
    o = vec4(r / white.x, g, g, b / white.y);
}";

/// For photos every pixel counts: the brightness of four of them in a texel, as light.
const FOUR: &str = "
uniform sampler2D bright, curve;
float at(ivec2 p) { return textureLod(curve, vec2((texelFetch(bright, p, 0).r * 255.0 + 0.5) / 256.0, 0.5), 0.0).r; }
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy) * 2;
    o = vec4(at(p), at(p + ivec2(1, 0)), at(p + ivec2(0, 1)), at(p + 1));
}";

/// Brightness of four pixels and their colour (behind the count of frames) to a colour for each
/// pixel, as light after the white balance.
const WHOLE: &str = "
uniform sampler2D src, count, curve; uniform float pieces;
float screen(float x) { return x <= 0.0031308 ? x * 12.92 : 1.055 * pow(x, 1.0 / 2.4) - 0.055; }
float light(float v) { return textureLod(curve, vec2((clamp(v, 0.0, 1.0) * 255.0 + 0.5) / 256.0, 0.5), 0.0).r; }
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), k = p & 1;
    float x = clamp(texelFetch(src, p >> 1, 0)[k.y * 2 + k.x], 0.0, 1.0) * pieces, i = min(floor(x), pieces - 1.0);
    float y = mix(screen(i / pieces), screen((i + 1.0) / pieces), x - i);
    vec3 n = textureLod(count, gl_FragCoord.xy / vec2(textureSize(src, 0) * 2), 0.0).rgb;
    vec2 c = n.gb / max(n.r, 1e-3) - 128.0 / 255.0;
    o = vec4(light(y + 1.402 * c.g), light(y - 0.344136 * c.r - 0.714136 * c.g), light(y + 1.772 * c.r), 1.0);
}";

/// The new frame into the running mean where nothing moved: less noise in the finder.
const STEADY: &str = "
uniform sampler2D now, before; uniform vec2 noise; uniform float keep;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    vec4 n = texelFetch(now, p, 0), b = texelFetch(before, p, 0);
    // Nine neighbours in four reads, the near ones count more.
    vec2 one = 1.0 / vec2(textureSize(now, 0)), at = gl_FragCoord.xy * one;
    vec4 dn = vec4(0.0), db = vec4(0.0);
    for (int i = 0; i < 4; i++) {
        vec2 q = at + (vec2(i & 1, i >> 1) - 0.5) * one;
        dn += textureLod(now, q, 0.0); db += textureLod(before, q, 0.0);
    }
    vec4 d = (dn - db) / 4.0;
    float mean = max(dot(dn, vec4(0.25)) / 4.0, 0.0);
    float var = (noise.x * mean + noise.y) * 0.140625;
    float moved = dot(d, d) / 4.0 / max(var * 2.0, 1e-9);
    o = mix(n, b, keep * exp(-max(moved - 1.0, 0.0) * 0.5));
}";

/// Brightness of a small copy as a logarithm, and its square.
const SMALL: &str = "
uniform sampler2D src; uniform int ready; uniform vec3 white; uniform float gain; uniform sampler2D falloff; uniform int has_falloff;
void main() {
    // Four places of a smaller copy, each a quarter of this one.
    vec2 cell = vec2(textureSize(src, 0)) / vec2(SIZE);
    float lod = max(log2(max(cell.x, cell.y) * 0.5), 0.0);
    vec3 c = vec3(0.0);
    for (int i = 0; i < 4; i++) {
        vec4 t = textureLod(src, (gl_FragCoord.xy + (vec2(i & 1, i >> 1) - 0.5) * 0.5) / vec2(SIZE), lod);
        c += ready == 1 ? pow(t.rgb, vec3(2.2)) : vec3(t.r, (t.g + t.b) * 0.5, t.a);
    }
    c = max(c * 0.25, 0.0) * white;
    if (has_falloff == 1) c *= texture(falloff, gl_FragCoord.xy / vec2(SIZE)).rgb;
    float l = log2(max(dot(c, vec3(0.25, 0.65, 0.1)) * gain, 1e-4));
    o = vec4(l, l * l, 0.0, 1.0);
}";

const BLUR: &str = "
uniform sampler2D src; uniform ivec2 dir;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), last = textureSize(src, 0) - 1;
    vec4 s = vec4(0.0);
    for (int i = -RADIUS; i <= RADIUS; i++) s += texelFetch(src, clamp(p + dir * i, ivec2(0), last), 0);
    o = s / float(2 * RADIUS + 1);
}";

/// A line for every place that follows large steps of brightness and leaves the fine ones: the
/// light of the place without a halo at edges.
const LINE: &str = "
uniform sampler2D src;
void main() {
    vec2 m = texelFetch(src, ivec2(gl_FragCoord.xy), 0).rg;
    float var = max(m.g - m.r * m.r, 0.0), a = var / (var + 0.35);
    o = vec4(a, m.r * (1.0 - a), 0.0, 1.0);
}";

/// From linear light of the scene to the screen, the same for the finder and the photo.
const LOOK: &str = "
uniform mat3 matrix; uniform float gain, shadows, highlights, contrast, colour; uniform vec3 tint; uniform int mono;
uniform sampler2D line;
vec3 to_screen(vec3 c) { return mix(c * 12.92, 1.055 * pow(max(c, 1e-6), vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c)); }
float shoulder(float x) {
    // Straight in the middle, a toe below and a soft end above.
    const float m = 0.22, l = 0.4, l0 = (1.0 - m) * l;
    float toe = m * pow(max(x, 0.0) / m, 1.33), mid = m + (x - m);
    float s1 = m + l0, c2 = 1.0 / (1.0 - s1);
    float top = 1.0 - (1.0 - s1) * exp(-c2 * (x - s1));
    float w0 = 1.0 - smoothstep(0.0, m, x), w2 = step(s1, x);
    return toe * w0 + mid * (1.0 - w0 - w2) + top * w2;
}
vec3 look(vec3 c, vec2 uv) {
    // `c` has the white balance; a colour above the full range of a pixel is not known: grey.
    float full = max(max(c.r, c.g), c.b);
    c = mix(c, vec3(full), smoothstep(0.92, 1.05, min(min(c.r, c.g), c.b) * 0.5 + full * 0.5));
    c = max(matrix * c, 0.0) * gain * tint;
    float y = max(dot(c, vec3(0.2126, 0.7152, 0.0722)), 1e-5);
    vec2 k = texture(line, uv).rg;
    float base = k.r * log2(y) + k.g - log2(0.18);
    // Dark places come up and bright ones go down as a whole, with their detail untouched.
    float lift = shadows * 1.9 * smoothstep(0.3, 3.5, -base) * (1.0 - 0.45 * smoothstep(4.5, 8.0, -base));
    float drop = highlights * 1.3 * smoothstep(0.4, 3.0, base);
    c *= exp2(lift - drop);
    c = 0.18 * pow(max(c, 1e-6) / 0.18, vec3(contrast));
    y = dot(c, vec3(0.2126, 0.7152, 0.0722));
    c = mix(vec3(y), c, colour);
    // Half by brightness, half by channel: colours neither turn nor burn.
    float s = max(y, 1e-5);
    vec3 keep = c * (shoulder(s) / s), each = vec3(shoulder(c.r), shoulder(c.g), shoulder(c.b));
    c = mix(each, keep, 0.4);
    if (mono == 1) c = vec3(dot(c, vec3(0.3, 0.55, 0.15)));
    return to_screen(clamp(c, 0.0, 1.0));
}
";

/// The finder and photos of cameras that make the picture themselves.
const VIEW: &str = "
uniform sampler2D src, falloff; uniform int ready, has_falloff, zebra, peak; uniform vec3 white; uniform vec4 crop; uniform ivec2 turn;
uniform vec2 size; uniform ivec2 red; uniform int whole; uniform float calm; uniform vec2 noise;
vec4 at(vec2 uv, vec2 off, float lod) { return textureLod(src, uv + off / vec2(textureSize(src, 0)), lod); }
void main() {
    vec2 u = gl_FragCoord.xy / size;
    if (turn.y == 1) u.x = 1.0 - u.x;
    vec2 s = turn.x == 0 ? u : turn.x == 1 ? vec2(u.y, 1.0 - u.x) : turn.x == 2 ? 1.0 - u : vec2(1.0 - u.y, u.x);
    vec2 uv = crop.xy + s * crop.zw;
    vec3 c;
    if (ready == 1) {
        c = pow(texture(src, uv).rgb, vec3(2.2)) * white;
    } else {
        vec2 step_ = crop.zw * vec2(textureSize(src, 0)) / (turn.x % 2 == 0 ? size : size.yx);
        float lod = max(log2(max(step_.x, step_.y)), 0.0);
        // Each colour of a block sits in its own corner, unless the chip has brought them together.
        vec2 r = whole == 1 ? vec2(0.0) : 0.25 - vec2(red) * 0.5, b = -r;
        vec4 t = vec4(at(uv, r, lod).r, at(uv, vec2(b.x, r.y), lod).g, at(uv, vec2(r.x, b.y), lod).b, at(uv, b, lod).a);
        c = vec3(t.r, (t.g + t.b) * 0.5, t.a);
        if (calm > 0.0) {
            // Colour from a wider place where noise would speckle it, and from a yet wider one
            // where the two agree; brightness only from the nearest.
            float far = exp2(lod + 4.0) * 0.6;
            vec4 w = textureLod(src, uv, lod + 2.0);
            vec4 v = 0.25 * (at(uv, vec2(far, far * 0.4), lod + 4.0) + at(uv, vec2(-far, -far * 0.4), lod + 4.0)
                + at(uv, vec2(-far * 0.4, far), lod + 4.0) + at(uv, vec2(far * 0.4, -far), lod + 4.0));
            vec4 n = textureLod(src, uv, lod + 1.0);
            vec3 m = vec3(w.r, (w.g + w.b) * 0.5, w.a), f = vec3(v.r, (v.g + v.b) * 0.5, v.a);
            float var = noise.x * max(m.g, 0.0) + noise.y;
            vec2 near = m.rb - m.g, wide = f.rb - f.g, d = near - wide;
            near = mix(near, wide, exp(-dot(d, d) / (var * 1.2 + 1e-9)));
            d = c.rb - c.g - near;
            float g = c.g, e = (n.g + n.b) * 0.5 - g;
            g += e * 0.7 * calm * exp(-e * e / (var * 3.0 + 1e-9));
            d = mix(near, c.rb - c.g, 1.0 - calm * exp(-dot(d, d) / (var * 40.0 + 1e-9)));
            c = vec3(g + d.x, g, g + d.y);
        }
        c *= white;
        if (has_falloff == 1) c *= texture(falloff, uv).rgb;
    }
    float top = max(max(c.r / white.r, c.g / white.g), c.b / white.b);
    vec3 v = look(c, uv);
    if (zebra == 1 && top > 0.97 && mod(gl_FragCoord.x + gl_FragCoord.y, 18.0) < 7.0) v = mix(v, vec3(1.0, 0.25, 0.3), 0.75);
    if (peak == 1) {
        vec2 e = 1.0 / vec2(textureSize(src, 0));
        float gx = texture(src, uv + vec2(e.x, 0.0)).g - texture(src, uv - vec2(e.x, 0.0)).g;
        float gy = texture(src, uv + vec2(0.0, e.y)).g - texture(src, uv - vec2(0.0, e.y)).g;
        float g = max(texture(src, uv).g, 0.002);
        float k = length(vec2(gx, gy)) / sqrt(g * g + noise.x * g + noise.y);
        v = mix(v, vec3(0.2, 1.0, 0.45), smoothstep(0.28, 0.5, k));
    }
    o = vec4(v, 1.0);
}";

/// Green for every pixel, along the edge and not across it.
const GREEN: &str = "
uniform sampler2D src; uniform ivec2 red; uniform vec3 white;
ivec2 full;
float at(ivec2 p) {
    // Mirrored at the border, which keeps the order of colours.
    p = abs(p); p = full - 1 - abs(full - 1 - p);
    vec4 t = texelFetch(src, p >> 1, 0);
    ivec2 c = p & 1;
    return c == red ? t.r * white.r : c == 1 - red ? t.a * white.b : (c.y == red.y ? t.g : t.b) * white.g;
}
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy); full = textureSize(src, 0) * 2;
    float c = at(p), g = c;
    ivec2 k = p & 1;
    if (k == red || k == 1 - red) {
        const ivec2 x = ivec2(1, 0), y = ivec2(0, 1);
        float n = at(p - y), s = at(p + y), w = at(p - x), e = at(p + x);
        float n2 = at(p - 2 * y), s2 = at(p + 2 * y), w2 = at(p - 2 * x), e2 = at(p + 2 * x);
        // How rough the way up and down is, and the way across, over a wider place.
        float v = abs(n - s) + abs(2.0 * c - n2 - s2), h = abs(w - e) + abs(2.0 * c - w2 - e2);
        v += 0.5 * (abs(at(p + ivec2(-1, -1)) - at(p + ivec2(-1, 1))) + abs(at(p + ivec2(1, -1)) - at(p + ivec2(1, 1))));
        h += 0.5 * (abs(at(p + ivec2(-1, -1)) - at(p + ivec2(1, -1))) + abs(at(p + ivec2(-1, 1)) - at(p + ivec2(1, 1))));
        float gv = (n + s) * 0.5 + (2.0 * c - n2 - s2) * 0.25, gh = (w + e) * 0.5 + (2.0 * c - w2 - e2) * 0.25;
        gv = clamp(gv, min(n, s), max(n, s) + 0.5 * abs(n - s)); gh = clamp(gh, min(w, e), max(w, e) + 0.5 * abs(w - e));
        float e0 = 1e-3 + 0.02 * c;
        float wv = 1.0 / ((v + e0) * (v + e0)), wh = 1.0 / ((h + e0) * (h + e0));
        g = (gv * wv + gh * wh) / (wv + wh);
    }
    o = vec4(g, c, 0.0, 1.0);
}";

/// Red and blue by their distance to green, which is smooth where the colour is one.
const COLOURS: &str = "
uniform sampler2D src; uniform ivec2 red;
vec2 at(ivec2 p) {
    ivec2 full = textureSize(src, 0);
    p = abs(p); p = full - 1 - abs(full - 1 - p);
    return texelFetch(src, p, 0).rg;
}
float d(ivec2 p) { vec2 t = at(p); return t.g - t.r; }
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), k = p & 1;
    vec2 t = at(p); float g = t.r, r, b;
    const ivec2 x = ivec2(1, 0), y = ivec2(0, 1);
    if (k == red || k == 1 - red) {
        ivec2 a = ivec2(1, 1), c = ivec2(1, -1);
        float a0 = d(p - a), a1 = d(p + a), c0 = d(p - c), c1 = d(p + c);
        float ga = abs(a0 - a1) + abs(at(p - a).r - at(p + a).r) + 1e-3, gc = abs(c0 - c1) + abs(at(p - c).r - at(p + c).r) + 1e-3;
        float m = ((a0 + a1) * gc + (c0 + c1) * ga) * 0.5 / (ga + gc);
        if (k == red) { r = t.g; b = g + m; } else { b = t.g; r = g + m; }
    } else {
        float across = (d(p - x) + d(p + x)) * 0.5, down = (d(p - y) + d(p + y)) * 0.5;
        if (k.y == red.y) { r = g + across; b = g + down; } else { r = g + down; b = g + across; }
    }
    o = vec4(r, g, b, 1.0);
}";

/// Light to a scale where noise is about the same everywhere (one), and back. The white balance
/// comes first, so that grey has no colour at any brightness.
const SCALE: &str = "
uniform vec2 noise;
vec3 flat_(vec3 c) { return 2.0 / noise.x * sqrt(max(noise.x * c + 0.375 * noise.x * noise.x + noise.y, 0.0)); }
// The mean of roots is less than the root of the mean: what was smoothed comes back a bit higher.
vec3 back(vec3 f, float calm) { f = max(f, 0.0) * noise.x * 0.5; return (f * f - (0.375 - 0.25 * calm) * noise.x * noise.x - noise.y) / noise.x; }
vec3 split(vec3 f) { return vec3(dot(f, vec3(0.25, 0.5, 0.25)), f.r - f.g, f.b - f.g); }
vec3 join_(vec3 s) { float g = s.x - 0.25 * (s.y + s.z); return vec3(s.y + g, g, s.z + g); }
";

const FLAT: &str = "
uniform sampler2D src, count; uniform int has_count;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    // The last number: what is left of the noise after joining frames.
    float n = has_count == 1 ? 1.0 / sqrt(max(texelFetch(count, p >> 1, 0).r, 1.0)) : 1.0;
    o = vec4(split(flat_(texelFetch(src, p, 0).rgb)), n);
}";

/// One round of smoothing that stops at edges; each round looks twice as far.
const CALM: &str = "
uniform sampler2D src; uniform int far; uniform vec2 strength;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), last = textureSize(src, 0) - 1;
    vec4 all_ = texelFetch(src, p, 0);
    vec3 c = all_.rgb, sum = vec3(0.0), w = vec3(0.0);
    vec2 s2 = strength * all_.a; s2 *= s2;
    if (far == 1 && strength.y > 0.0) {
        // A lone point among like neighbours is not of the scene.
        vec3 m = vec3(0.0), q = vec3(0.0);
        for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) if (x != 0 || y != 0) {
            vec3 t = texelFetch(src, clamp(p + ivec2(x, y), ivec2(0), last), 0).rgb; m += t; q += t * t;
        }
        m /= 8.0; q = sqrt(max(q / 8.0 - m * m, 0.0));
        c = mix(c, m, smoothstep(vec3(1.6), vec3(2.6), abs(c - m) / max(q, vec3(0.7 * all_.a))));
    }
    const float K[3] = float[3](0.375, 0.25, 0.0625);
    for (int y = -2; y <= 2; y++) for (int x = -2; x <= 2; x++) {
        vec3 t = texelFetch(src, clamp(p + ivec2(x, y) * far, ivec2(0), last), 0).rgb, e = t - c;
        float k = K[abs(x)] * K[abs(y)];
        float l = e.x * e.x / max(s2.x, 1e-6), q = dot(e.yz, e.yz) / max(s2.y, 1e-6);
        // Colour may cross a small step of brightness, brightness never.
        vec3 v = k * vec3(exp(-l), vec2(exp(-q - l * 0.12)));
        sum += t * v; w += v;
    }
    o = vec4(sum / w, all_.a);
}";

/// The finished photo.
const FINISH: &str = "
uniform sampler2D src, falloff; uniform int has_falloff; uniform vec4 crop; uniform ivec2 turn; uniform vec2 size; uniform float sharp, calm;
float y(ivec2 p, ivec2 last) { return texelFetch(src, clamp(p, ivec2(0), last), 0).x; }
void main() {
    vec2 u = gl_FragCoord.xy / size;
    if (turn.y == 1) u.x = 1.0 - u.x;
    vec2 s = turn.x == 0 ? u : turn.x == 1 ? vec2(u.y, 1.0 - u.x) : turn.x == 2 ? 1.0 - u : vec2(1.0 - u.y, u.x);
    vec2 uv = crop.xy + s * crop.zw;
    vec4 all_ = texture(src, uv); vec3 f = all_.rgb;
    ivec2 last = textureSize(src, 0) - 1, p = ivec2(uv * vec2(last + 1));
    float near = (y(p + ivec2(1, 0), last) + y(p - ivec2(1, 0), last) + y(p + ivec2(0, 1), last) + y(p - ivec2(0, 1), last)) * 0.25;
    float wide = (y(p + ivec2(2, 2), last) + y(p + ivec2(-2, 2), last) + y(p + ivec2(2, -2), last) + y(p - ivec2(2, 2), last)) * 0.25;
    float d = (f.x - near) * 1.1 + (near - wide) * 0.35;
    // What is no stronger than the noise left over is not detail.
    d *= smoothstep(0.4, 2.0, abs(d) / all_.a);
    f.x += clamp(d * sharp, -0.18 * f.x, 0.18 * f.x);
    vec3 c = max(back(join_(f), calm), 0.0);
    if (has_falloff == 1) c *= texture(falloff, uv).rgb;
    o = vec4(look(c, uv), 1.0);
}";

pub fn planes() -> String {
    format!("{HEAD}{PLANES}")
}
pub fn made() -> String {
    format!("{HEAD}{MADE}")
}
pub fn four() -> String {
    format!("{HEAD}{FOUR}")
}
pub fn whole() -> String {
    format!("{HEAD}{WHOLE}")
}
pub fn steady() -> String {
    format!("{HEAD}{STEADY}")
}
pub fn small(w: u32, h: u32) -> String {
    format!("{HEAD}{}", SMALL.replace("SIZE", &format!("ivec2({w}, {h})")))
}
pub fn blur(radius: u32) -> String {
    format!("{HEAD}{}", BLUR.replace("RADIUS", &radius.to_string()))
}
pub fn line() -> String {
    format!("{HEAD}{LINE}")
}
pub fn view() -> String {
    format!("{HEAD}{LOOK}{VIEW}")
}
pub fn green() -> String {
    format!("{HEAD}{GREEN}")
}
pub fn colours() -> String {
    format!("{HEAD}{COLOURS}")
}
pub fn flat() -> String {
    format!("{HEAD}{SCALE}{FLAT}")
}
pub fn calm() -> String {
    format!("{HEAD}{CALM}")
}
pub fn finish() -> String {
    format!("{HEAD}{SCALE}{LOOK}{FINISH}")
}
