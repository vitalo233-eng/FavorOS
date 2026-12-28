#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

// The lock screen before the wave from the fingerprint reader: like snow before a plough. All that
// was nearer than the wave is pressed together in front of it.
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;
uniform vec2 u_origin;
uniform float u_wide;
uniform float u_radius;
uniform float u_way;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// `r` after the push: where it was before it.
vec4 before(vec2 dir, float r, float radius) {
    float q = pow(max(r * r * r - radius * radius * radius, 0.0), 0.3333333);
    vec2 p = u_origin + dir * q;
    vec2 uv = vec2(p.x / u_wide, 1.0 - p.y);
    vec2 inside = step(vec2(0.0), uv) * step(uv, vec2(1.0));
    return texture2D(tex, clamp(uv, 0.0, 1.0)) * inside.x * inside.y;
}

void main() {
    // The rows of the picture lie from the bottom up.
    vec2 p = vec2(v_coords.x * u_wide, 1.0 - v_coords.y);
    vec2 v = p - u_origin;
    float r = length(v);
    vec2 dir = v / max(r, 0.0001);
    // The colours part a little where the push is strong.
    float near = exp(-max(r - u_radius, 0.0) * 5.0) * smoothstep(0.0, 0.05, u_way);
    float part = 0.012 * near;
    vec4 mid = before(dir, r, u_radius);
    float red = before(dir, r, u_radius + part).r;
    float blue = before(dir, r, max(u_radius - part, 0.0)).b;
    vec4 color = vec4(red, mid.g, blue, mid.a);
    color.rgb = min(color.rgb * (1.0 + 0.5 * near), vec3(1.0));
    color *= smoothstep(0.0, 0.09, r - u_radius) * (1.0 - smoothstep(0.75, 1.0, u_way)) * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif
    gl_FragColor = color;
}
