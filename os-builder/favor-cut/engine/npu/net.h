/* The small network of Super Scale in whole numbers: twice the size, for the Hexagon vector unit (HVX, v68 and later).
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * A layer is rows of 12 lines, a line holds four neighbouring channels of every point: 32 points in a vector.
 * All layers are the same sum over N input vectors (what the 3x3 window sees), see eight() in net.c. */
#pragma once
#include <stddef.h>
#include <stdint.h>

#define NET_LINES 12 /* 48 channels */
#define NET_SIDE 128 /* zero bytes on both sides of a line */

/* Picture in: three planes of h+2 rows (zero rows above and below), NET_SIDE zero bytes on both sides of a row. */
static inline size_t net_in_stride(int w) { return ((size_t)w + 127) / 128 * 128 + 2 * NET_SIDE; }
static inline size_t net_in_bytes(int w, int h) { return 3 * (size_t)(h + 2) * net_in_stride(w); }
static inline size_t net_in_at(int w, int h, int plane, int y) { return ((size_t)plane * (h + 2) + y + 1) * net_in_stride(w) + NET_SIDE; }
/* Result: three planes of 2h rows of signed bytes, to be added to the picture enlarged the plain way. */
static inline size_t net_out_stride(int w) { return ((size_t)2 * w + 127) / 128 * 128; }
static inline size_t net_out_bytes(int w, int h) { return 3 * (size_t)2 * h * net_out_stride(w); }

typedef struct {
    int n, last;           /* input vectors of a sum; the last layer gives signed bytes */
    const int32_t *bias;   /* [48] */
    const uint32_t *mul;   /* [48] */
    const uint32_t *shift; /* [48] */
    const int32_t *w;      /* [6][n][8]: four weights each */
} net_layer;

#define NET_LAYERS 12
typedef struct {
    int layers;
    net_layer l[NET_LAYERS];
} net_model;

/* The file written by tools/quant.py; it must stay in memory, aligned to 8 bytes. 0 or an error. */
int net_read(net_model *m, const void *file, size_t size);

/* Memory for the points between the layers. */
static inline size_t net_line(int w) { return ((size_t)(w / 2) * 4 + 127) / 128 * 128 + 2 * NET_SIDE; }
static inline size_t net_work_bytes(int w, int h) { return 2 * (size_t)(h / 2 + 2) * NET_LINES * net_line(w); }

/* Row y (of h/2) of a layer. work: net_work_bytes, zero before the first use, aligned to 128; so are in and out.
 * look: NET_LOOK bytes for every thread, aligned to 128 as well (the stack of the module is too small for it). */
#define NET_LOOK (9 * NET_LINES * 128)
void net_row(const net_model *m, int layer, int y, int w, int h, const uint8_t *in, uint8_t *work, uint8_t *out, void *look);
