// From one shot into the next.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "depth.h"
#include "person.h"

namespace favor {
struct Way {
    enum Kind { Whip, Zoom, Turn, FarFirst, Through, Focus, PersonLast, Light, Signal, Flash, Ink, Prism, Kinds };
    int kind = Whip;
    float angle = 0, amount = 0.6f;
    float colour[3] = {1, 1, 1};
    bool deep() const { return kind == FarFirst || kind == Through || kind == Focus; }
};
struct WayMemory {
    DepthMemory a, b;
    PersonMemory person;
};
/// ms: the time there is for one frame, 0 as long as it takes: a slow card draws a smaller one then; reduced tells so.
/// t: 0…1. again: for how many frames one map of distances may do. longSide: at which size people are looked for.
bool way(const uint8_t *from, const uint8_t *to, int w, int h, float t, uint8_t *out, const Way &look, WayMemory &memory, int position, int again, int longSide, double ms = 0);
} // namespace favor
