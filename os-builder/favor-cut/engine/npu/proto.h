/* What the editor and its part inside the neural module say to each other over FastRPC.
 * SPDX-License-Identifier: GPL-3.0-or-later */
#pragma once
#include <stdint.h>

#define FAVOR_SKEL "libfavorcut_skel.so"
#define FAVOR_SKEL_ENTRY "favorcut_skel_handle_invoke"

/* The word that goes with a call: number of the call, of buffers in and out, of handles in and out. */
#define RPC_WORD(method, in, out) ((uint32_t)(method) << 24 | (uint32_t)(in) << 16 | (uint32_t)(out) << 8)
#define RPC_METHOD(w) ((w) >> 24 & 31)
#define RPC_IN(w) ((w) >> 16 & 255)
#define RPC_OUT(w) ((w) >> 8 & 255)
#define RPC_OUT_HANDLES(w) ((w) & 15)

enum {
    CALL_OPEN = 0,  /* FastRPC itself: opens a handle */
    CALL_CLOSE = 1,
    CALL_MODEL = 2, /* in: the file of the network; out: favor_said */
    CALL_RUN = 3,   /* in: favor_work, picture (net.h); out: result (net.h), favor_said */
    CALL_REST = 4,  /* in: favor_work; out: favor_said. The clock goes back to the system */
};

typedef struct {
    uint32_t w, h, threads, power; /* power: the voltage corner to hold while the film runs; 0 leaves it to the system */
} favor_work;

typedef struct {
    int32_t error;
    uint32_t threads;
    uint32_t units;  /* what the module says about its vector units */
    int32_t power;   /* answer to the request for power */
    uint64_t ticks;  /* 19.2 MHz, of the counting alone */
    uint64_t cycles;
} favor_said;
