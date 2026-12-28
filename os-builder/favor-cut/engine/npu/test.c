/* test MODEL W H : prints a checksum of what the network makes of a made-up picture. The same source for the PC
 * (plain C) and for a Hexagon processor (HVX, also emulated by qemu-hexagon): both must print the same.
 * SPDX-License-Identifier: GPL-3.0-or-later */
#include "net.h"

#ifdef __hexagon__
static long sys(long n, long a, long b, long c, long d)
{
    register long r6 __asm__("r6") = n, r0 __asm__("r0") = a, r1 __asm__("r1") = b, r2 __asm__("r2") = c, r3 __asm__("r3") = d;
    __asm__ volatile("trap0(#1)" : "+r"(r0) : "r"(r6), "r"(r1), "r"(r2), "r"(r3) : "memory");
    return r0;
}
static uint8_t heap[128 << 20] __attribute__((aligned(4096)));
static size_t used;
static void *need(size_t n) { void *p = heap + used; used += (n + 4095) & ~(size_t)4095; return p; }
static void say(const char *s) { size_t n = 0; while (s[n]) n++; sys(64, 1, (long)s, (long)n, 0); }
static size_t get(const char *path, void *to, size_t most)
{
    long f = sys(56, -100, (long)path, 0, 0), n, all = 0;
    while (f >= 0 && (n = sys(63, f, (long)((uint8_t *)to + all), (long)(most - all), 0)) > 0) all += n;
    return (size_t)all;
}
__attribute__((used)) void *memset(void *d, int c, size_t n) { volatile uint8_t *p = d; while (n--) *p++ = (uint8_t)c; return d; }
__attribute__((used)) void *memcpy(void *d, const void *s, size_t n) { volatile uint8_t *p = d; const uint8_t *q = s; while (n--) *p++ = *q++; return d; }
int main(int argc, char **argv);
__attribute__((used)) static void begin(long *sp) { sys(94, main((int)sp[0], (char **)(sp + 1)), 0, 0, 0); for (;;) {} }
__asm__(".globl _start\n_start:\n{ r0 = r29 }\n{ r29 = and(r29, #-128) }\n{ call begin }\n");
#else
#include <stdio.h>
#include <stdlib.h>
static void *need(size_t n) { void *p = aligned_alloc(4096, (n + 4095) & ~(size_t)4095); __builtin_memset(p, 0, n); return p; }
static void say(const char *s) { fputs(s, stdout); }
static size_t get(const char *path, void *to, size_t most) { FILE *f = fopen(path, "rb"); size_t n = f ? fread(to, 1, most, f) : 0; if (f) fclose(f); return n; }
#endif

static int number(const char *s) { int n = 0; while (*s) n = 10 * n + *s++ - '0'; return n; }

int main(int argc, char **argv)
{
    if (argc != 4) return 2;
    const int w = number(argv[2]), h = number(argv[3]);
    void *file = need(1 << 20);
    net_model m;
    if (net_read(&m, file, get(argv[1], file, 1 << 20))) { say("bad model\n"); return 1; }
    uint8_t *in = need(net_in_bytes(w, h)), *work = need(net_work_bytes(w, h)), *out = need(net_out_bytes(w, h)), *look = need(NET_LOOK);
    uint32_t seed = 1;
    for (int c = 0; c < 3; c++)
        for (int y = 0; y < h; y++)
            for (int x = 0; x < w; x++) {
                seed = seed * 1664525u + 1013904223u;
                const int v = (x * (c + 1) + y * 3) % 256 + ((x / 7 + y / 5) % 2 ? 60 : -60) + (int)(seed >> 27) - 16;
                in[net_in_at(w, h, c, y) + x] = (uint8_t)(v < 0 ? 0 : v > 255 ? 255 : v);
            }
    for (int l = 0; l < m.layers; l++)
        for (int y = 0; y < h / 2; y++) net_row(&m, l, y, w, h, in, work, out, look);
    uint32_t sum = 2166136261u; /* FNV-1a of the visible points only */
    int range = 0;
    for (int c = 0; c < 3; c++)
        for (int y = 0; y < 2 * h; y++)
            for (int x = 0; x < 2 * w; x++) {
                const int v = (int8_t)out[((size_t)c * 2 * h + y) * net_out_stride(w) + x];
                sum = (sum ^ (uint8_t)v) * 16777619u;
                if (v > range) range = v;
            }
    char text[24] = "00000000 range 000\n";
    for (int i = 0; i < 8; i++) text[i] = "0123456789abcdef"[sum >> (28 - 4 * i) & 15];
    text[15] = (char)('0' + range / 100), text[16] = (char)('0' + range / 10 % 10), text[17] = (char)('0' + range % 10);
    say(text);
    return 0;
}
