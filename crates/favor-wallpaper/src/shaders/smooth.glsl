// Smooth parts of an adaptive frame: the sparse picture, stretched, with this pixel's own grain.
// Spots with detail are left out for the wallpaper shader itself.
void main() {
    vec2 block = v_coords_raw() * u_sparse_uv.xy;
    // Stretched between blocks, a mark reaches half a block past its own: what moves out of it
    // is still drawn in full until the next block has been looked at.
    if (texture2D(u_detail, block).r >= 0.004) discard;
    vec2 uv = block + u_sparse_uv.zw;
    vec4 s = texture2D(u_sparse, uv);
    wall_grain = s.a;
    gl_FragColor = dithered(s.rgb);
}
