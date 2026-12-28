/* SPDX-License-Identifier: GPL-3.0-or-later */
#include "net.h"

#ifdef __HVX__
#include <hexagon_protos.h>
#include <hexagon_types.h>
#include <hvx_hexagon_protos.h>
typedef HVX_Vector vec;
#else
typedef struct { uint8_t b[128]; } vec;
#endif

int net_read(net_model *m, const void *file, size_t size)
{
    const uint8_t *p = file, *end = p + size;
    const uint32_t *h = file;
    if (size < 16 || h[0] != 0x55504e46 /* FNPU */ || h[1] != 1 || h[2] < 2 || h[2] > NET_LAYERS || h[3] != 48) return 1;
    m->layers = (int)h[2];
    p += 16;
    for (int i = 0; i < m->layers; i++) {
        net_layer *l = &m->l[i];
        if (end - p < 16 + 3 * 192) return 2;
        h = (const uint32_t *)p;
        l->n = (int)h[0];
        l->last = (int)h[1];
        if (l->n != (i ? 9 * NET_LINES : 12) || l->last != (i == m->layers - 1)) return 3;
        p += 16;
        l->bias = (const int32_t *)p, p += 192;
        l->mul = (const uint32_t *)p, p += 192;
        l->shift = (const uint32_t *)p, p += 192;
        l->w = (const int32_t *)p;
        if ((size_t)(end - p) < (size_t)l->n * 192) return 4;
        p += (size_t)l->n * 192;
        for (int c = 0; c < 48; c++)
            if (l->mul[c] > 65535 || l->shift[c] > 31) return 5;
    }
    return 0;
}

/* Eight results (two groups of four channels) of 32 points from n input vectors. */
#ifdef __HVX__
__attribute__((noinline)) static void eight(const vec *in, int n, const net_layer *l, int c, const int32_t *w, vec *to0, vec *to1, HVX_VectorPred keep)
{
    HVX_Vector a0 = Q6_V_vsplat_R(l->bias[c]), a1 = Q6_V_vsplat_R(l->bias[c + 1]), a2 = Q6_V_vsplat_R(l->bias[c + 2]), a3 = Q6_V_vsplat_R(l->bias[c + 3]);
    HVX_Vector a4 = Q6_V_vsplat_R(l->bias[c + 4]), a5 = Q6_V_vsplat_R(l->bias[c + 5]), a6 = Q6_V_vsplat_R(l->bias[c + 6]), a7 = Q6_V_vsplat_R(l->bias[c + 7]);
    const int64_t *p = (const int64_t *)w;
    for (int i = 0; i < n; i++) {
        const HVX_Vector v = in[i];
        const int64_t w01 = p[0], w23 = p[1], w45 = p[2], w67 = p[3];
        p += 4;
        a0 = Q6_Vw_vrmpyacc_VwVubRb(a0, v, (int32_t)w01), a1 = Q6_Vw_vrmpyacc_VwVubRb(a1, v, (int32_t)(w01 >> 32));
        a2 = Q6_Vw_vrmpyacc_VwVubRb(a2, v, (int32_t)w23), a3 = Q6_Vw_vrmpyacc_VwVubRb(a3, v, (int32_t)(w23 >> 32));
        a4 = Q6_Vw_vrmpyacc_VwVubRb(a4, v, (int32_t)w45), a5 = Q6_Vw_vrmpyacc_VwVubRb(a5, v, (int32_t)(w45 >> 32));
        a6 = Q6_Vw_vrmpyacc_VwVubRb(a6, v, (int32_t)w67), a7 = Q6_Vw_vrmpyacc_VwVubRb(a7, v, (int32_t)(w67 >> 32));
    }
    const HVX_Vector low = Q6_V_vsplat_R(l->last ? -127 : 0), high = Q6_V_vsplat_R(l->last ? 127 : 255), byte = Q6_V_vsplat_R(255);
#define POINT(a, k) Q6_V_vand_VV(Q6_Vw_vmin_VwVw(Q6_Vw_vmax_VwVw(Q6_Vw_vasr_VwR(Q6_Vw_vmpye_VwVuh(a, Q6_V_vsplat_R(l->mul[c + k])), l->shift[c + k]), low), high), byte)
#define FOUR(a, b, d, e, k) \
    Q6_V_vor_VV(Q6_V_vor_VV(POINT(a, k), Q6_Vw_vasl_VwR(POINT(b, k + 1), 8)), Q6_V_vor_VV(Q6_Vw_vasl_VwR(POINT(d, k + 2), 16), Q6_Vw_vasl_VwR(POINT(e, k + 3), 24)))
    Q6_vmem_QRIV(keep, to0, FOUR(a0, a1, a2, a3, 0));
    Q6_vmem_QRIV(keep, to1, FOUR(a4, a5, a6, a7, 4));
}
#else
static void eight(const vec *in, int n, const net_layer *l, int c, const int32_t *w, vec *to0, vec *to1, int keep)
{
    for (int k = 0; k < 8; k++)
        for (int x = 0; x < 32; x++) {
            int32_t a = l->bias[c + k];
            for (int i = 0; i < n; i++)
                for (int j = 0; j < 4; j++) a += in[i].b[4 * x + j] * ((const int8_t *)&w[8 * i + k])[j];
            int32_t v = (int32_t)(((int64_t)a * l->mul[c + k]) >> 16) >> l->shift[c + k];
            const int low = l->last ? -127 : 0, high = l->last ? 127 : 255;
            v = v < low ? low : v > high ? high : v;
            if (4 * x < keep) (k < 4 ? to0 : to1)->b[4 * x + k % 4] = (uint8_t)v;
        }
}
#endif

static inline void look(vec *to, const uint8_t *from)
{
#ifdef __HVX__
    *to = *(const HVX_UVector *)from;
#else
    __builtin_memcpy(to, from, 128);
#endif
}

/* What the 4x4 window of the first layer sees of a row, for 32 points two apart. */
static inline void look_wide(vec *to, const uint8_t *row)
{
#ifdef __HVX__
    *to = Q6_V_lo_W(Q6_W_vshuff_VVR(*(const HVX_UVector *)(row + 2), *(const HVX_UVector *)row, -2));
#else
    for (int x = 0; x < 32; x++) __builtin_memcpy(to->b + 4 * x, row + 2 * x, 4);
#endif
}

void net_row(const net_model *m, int layer, int y, int w, int h, const uint8_t *in, uint8_t *work, uint8_t *out, void *look_at)
{
    const net_layer *l = &m->l[layer];
    const int W = w / 2, H = h / 2;
    const size_t line = net_line(w), row = line * NET_LINES, half = row * (H + 2);
    const uint8_t *from = work + (layer & 1 ? 0 : half) + row; /* the layers take turns with two buffers */
    uint8_t *to = work + (layer & 1 ? half : 0) + row;
    vec *const see = look_at;

    for (int x = 0; x < W; x += 32) {
        vec *s = see;
        if (layer == 0) {
            for (int c = 0; c < 3; c++)
                for (int r = -1; r < 3; r++) look_wide(s++, in + net_in_at(w, h, c, 2 * y + r) + 2 * x - 1);
        } else {
            for (int dy = -1; dy < 2; dy++) {
                const uint8_t *p = from + (ptrdiff_t)row * (y + dy) + NET_SIDE + 4 * x;
#ifdef __HVX__
                /* The next row, before it is needed: 12 lines, a vector and its neighbours of each. */
                if (dy == 1 && y + 2 < H) Q6_l2fetch_AP((void *)(p + row - 128), Q6_P_combine_RR(line, 384 << 16 | NET_LINES));
#endif
                for (int dx = -1; dx < 2; dx++)
                    for (int g = 0; g < NET_LINES; g++) look(s++, p + line * g + 4 * dx);
            }
        }
        const int left = (W - x) * 4 < 128 ? (W - x) * 4 : 128;
        for (int c = 0; c < 48; c += 8) {
            uint8_t *a, *b;
            if (l->last) { /* a line is a row of the picture: four rows for every colour */
                const size_t s2 = net_out_stride(w);
                a = out + s2 * ((size_t)(c / 16) * 2 * h + 4 * y + c / 4 % 4) + 4 * x;
                b = a + s2;
            } else {
                a = to + row * y + line * (c / 4) + NET_SIDE + 4 * x;
                b = a + line;
            }
#ifdef __HVX__
            eight(see, l->n, l, c, l->w + (size_t)c * l->n, (vec *)a, (vec *)b, left == 128 ? Q6_Q_vcmp_eq_VbVb(see[0], see[0]) : Q6_Q_vsetq_R(left));
#else
            eight(see, l->n, l, c, l->w + (size_t)c * l->n, (vec *)a, (vec *)b, left);
#endif
        }
    }
}
