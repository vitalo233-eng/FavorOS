// How far everything in the picture is.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
#include <memory>

namespace favor {
struct DepthLook {
    int mode = 0;       // 0 lens, 1 fog, 2 the map, 3 only what is near, 4 colour only in focus
    bool follow = true; // sharp is what stands at the point; else at the distance
    float x = 0.5f, y = 0.5f, distance = 0.5f; // 1 the nearest
    float zone = 0.1f, amount = 0.5f;
    float colour[3] = {0.8f, 0.85f, 0.9f};
};
class DepthMemory
{
public:
    DepthMemory();
    ~DepthMemory();
    struct Data;
    std::unique_ptr<Data> d;
};
bool depthReady(bool wait);
/// ms the network needs for one picture.
double depthTime();
/// again: the map of a frame near by will do, as there is no time for a new one.
bool depth(const uint8_t *in, int w, int h, uint8_t *out, const DepthLook &look, DepthMemory &memory, int position, int again);
} // namespace favor
