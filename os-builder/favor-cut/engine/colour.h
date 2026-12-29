// Colour for a black and white film, light for a dark one.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
#include <memory>
#include <mutex>

namespace favor {
class ColourMemory
{
public:
    ColourMemory();
    ~ColourMemory();
    struct Data;
    std::unique_ptr<Data> d;
};
struct ColourLook { float amount = 1, rich = 1, warm = 0, steady = 0.7f; };
bool colourReady(bool wait);
/// ms the network needs for one picture.
double colourTime();
/// again: the colours of a frame near by will do, as there is no time for new ones.
bool colour(const uint8_t *in, int w, int h, uint8_t *out, const ColourLook &look, ColourMemory &memory, int position, int again);

struct LightLook { float amount = 0.6f, black = 0.3f, clean = 0.5f, rich = 0.3f; };
class LightMemory
{
public:
    std::mutex lock;
    int position = -1000;
    float mean = 0, low = 0, high = 1;
};
bool light(const uint8_t *in, int w, int h, uint8_t *out, const LightLook &look, LightMemory &memory, int position);
} // namespace favor
