/* The part of the engine that lives in the neural module (Hexagon, HVX).
 * Built by upstream clang and lld alone; the system calls of the module are declared in dsp_common.h.
 * SPDX-License-Identifier: GPL-3.0-or-later */
#include "dsp_common.h"
#include "net.h"
#include "pool.h"
#include "proto.h"

__attribute__((visibility("hidden"), used)) void *memcpy(void *d, const void *s, size_t n) { uint8_t *p = d; const uint8_t *q = s; while (n--) *p++ = *q++; return d; }
__attribute__((visibility("hidden"), used)) void *memset(void *d, int c, size_t n) { uint8_t *p = d; while (n--) *p++ = (uint8_t)c; return d; }

extern void *memalign(size_t, size_t) __attribute__((weak));
extern void free(void *) __attribute__((weak));

/* Request for a clock (type 7, "DCVS v2"), as declared in the MIT-licensed lightforge-hvx and tinygrad. */
typedef struct {
    int type, pad0;
    _Bool enable;
    char option;
    _Bool set_latency;
    int latency;
    _Bool set_params;
    short pad1;
    char target, least, most;
    int pad2[3];
} power_request;
extern int HAP_power_set(void *who, void *request) __attribute__((weak));
static int me;
static uint32_t held;

static int hold_power(uint32_t corner)
{
    if (corner == held) return 0;
    if (!HAP_power_set) return -1;
    power_request q;
    memset(&q, 0, sizeof q);
    q.type = 7;
    q.enable = corner == 0;
    q.set_latency = 1;
    q.latency = corner ? 100 : 65535;
    q.set_params = 1;
    q.target = (char)corner;
    const int rc = HAP_power_set(&me, &q);
    if (rc == 0) held = corner;
    return rc;
}

static uint8_t *file, *work;
static size_t work_size;
static uint32_t work_w, work_h;
static net_model model;
static lfpool pool;
static uint8_t look[LFP_MAX][NET_LOOK] __attribute__((aligned(128)));

typedef struct {
    int w, h;
    const uint8_t *in;
    uint8_t *out;
} job;

static void rows(lfpool *p, int tid, void *arg)
{
    const job *j = arg;
    for (int l = 0; l < model.layers; l++) {
        lfpool_barrier(p); /* a layer looks at the rows around: the one before it must be ready */
        for (uint32_t y; (y = lfpool_next(p)) < (uint32_t)j->h / 2;) net_row(&model, l, (int)y, j->w, j->h, j->in, work, j->out, look[tid]);
    }
    lfpool_barrier(p);
}

static void take_model(const dsp_remote_arg *a, favor_said *said)
{
    if (!memalign || !free) { said->error = 10; return; }
    if (file) free(file);
    model.layers = 0;
    file = memalign(128, a[0].buf.nLen);
    if (!file) { said->error = 11; return; }
    memcpy(file, a[0].buf.pv, a[0].buf.nLen);
    said->error = net_read(&model, file, a[0].buf.nLen);
    if (said->error) model.layers = 0;
}

static void run(const dsp_remote_arg *a, favor_said *said)
{
    favor_work q;
    memcpy(&q, a[0].buf.pv, sizeof q);
    if (!model.layers) { said->error = 20; return; }
    if (q.w < 16 || q.h < 16 || q.w > 4096 || q.h > 4096 || (q.w | q.h) & 1 || a[1].buf.nLen < net_in_bytes((int)q.w, (int)q.h)
        || a[2].buf.nLen < net_out_bytes((int)q.w, (int)q.h) || ((uintptr_t)a[1].buf.pv | (uintptr_t)a[2].buf.pv) & 127) { said->error = 21; return; }
    const size_t need = net_work_bytes((int)q.w, (int)q.h);
    if (need > work_size) {
        if (work) free(work);
        work = memalign(128, need);
        work_size = work ? need : 0;
        work_w = 0;
        if (!work) { said->error = 22; return; }
    }
    if (work_w != q.w || work_h != q.h) memset(work, 0, need), work_w = q.w, work_h = q.h;

    said->power = hold_power(q.power);
    said->units = qurt_hvx_get_units ? (uint32_t)qurt_hvx_get_units() : 0;
    const uint32_t most = said->units >> 8 & 0xff; /* vector contexts of 128 bytes */
    uint32_t threads = q.threads < 1 ? 1 : q.threads;
    if (most && threads > most) threads = most;
    if (!qurt_hvx_lock || qurt_hvx_lock(QURT_HVX_MODE_128B)) { said->error = 23; return; }
    job j = {(int)q.w, (int)q.h, a[1].buf.pv, a[2].buf.pv};
    const uint64_t t = read_utimer(), c = read_pcycle();
    const int lost = lfpool_run(&pool, (int)threads, rows, &j);
    said->ticks = read_utimer() - t;
    said->cycles = read_pcycle() - c;
    said->threads = (uint32_t)lfpool_nthreads(&pool);
    if (!lost) qurt_hvx_unlock();
}

EXPORT int favorcut_skel_handle_invoke(uint64_t handle, uint32_t word, dsp_remote_arg *a)
{
    (void)handle;
    const uint32_t in = RPC_IN(word), out = RPC_OUT(word);
    favor_said said;
    memset(&said, 0, sizeof said);
    switch (RPC_METHOD(word)) {
    case CALL_OPEN:
        if (in != 2 || RPC_OUT_HANDLES(word) != 1) return 0x20;
        a[2].h64 = 0x46430001;
        return 0;
    case CALL_CLOSE:
        hold_power(0);
        return 0;
    case CALL_MODEL:
        if (in != 1 || out != 1 || a[1].buf.nLen != sizeof said) return 0x21;
        take_model(a, &said);
        break;
    case CALL_RUN:
        if (in != 2 || out != 2 || a[0].buf.nLen != sizeof(favor_work) || a[3].buf.nLen != sizeof said) return 0x22;
        run(a, &said);
        break;
    case CALL_REST:
        if (in != 1 || out != 1 || a[1].buf.nLen != sizeof said) return 0x23;
        said.power = hold_power(0);
        break;
    default:
        return 0x2f;
    }
    memcpy(a[in + out - 1].buf.pv, &said, sizeof said);
    return 0;
}
