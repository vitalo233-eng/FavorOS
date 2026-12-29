#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

// A layer of the shell (icons, bar, dock) while the wave from the pen passes under it: it bends as
// a picture seen through water. Lengths in heights of the screen.
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;
uniform vec2 u_origin;
// The layer on the screen: corner and size.
uniform vec4 u_rect;
uniform float u_radius;
uniform float u_strength;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// `p` of the screen, with nothing beyond the edge of the layer.
vec4 at(vec2 p) {
    vec2 uv = (p - u_rect.xy) / u_rect.zw;
    uv.y = 1.0 - uv.y;
    vec2 inside = step(vec2(0.0), uv) * step(uv, vec2(1.0));
    return texture2D(tex, clamp(uv, 0.0, 1.0)) * inside.x * inside.y;
}

void main() {
    // The rows of the picture lie from the bottom up.
    vec2 p = u_rect.xy + vec2(v_coords.x, 1.0 - v_coords.y) * u_rect.zw;
    vec2 v = p - u_origin;
    float r = length(v);
    vec2 dir = v / max(r, 0.0001);
    float d = r - u_radius;
    float swell = exp(-d * d * 180.0) * u_strength;
    // Pushed out by the crest, drawn back behind it.
    float push = swell * (0.016 + 0.010 * sin(d * 34.0));
    vec4 mid = at(p - dir * push);
    // The colours part a little.
    float red = at(p - dir * push * 1.10).r;
    float blue = at(p - dir * push * 0.90).b;
    vec4 color = vec4(red, mid.g, blue, mid.a);
    color.rgb = min(color.rgb * (1.0 + 0.45 * swell), vec3(1.0)) * alpha;
    color.a *= alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0) {
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
    }
#endif
    gl_FragColor = color;
}
