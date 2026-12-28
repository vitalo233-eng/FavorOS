// Per-column values of an adaptive frame, one row each (see `line_of` in common.glsl).
void main() {
    float row = floor(v_coords_raw().y * LINE_ROWS);
    if (row < ACCENT_ROW) gl_FragColor = LINE_VALUES;
    else if (row < ACCENT_ROW + 1.0) gl_FragColor = vec4(accent_hi(), 1.0);
    else if (row < ACCENT_ROW + 2.0) gl_FragColor = vec4(accent_pos(), 1.0);
    else gl_FragColor = vec4(accent_neg(), 1.0);
}
