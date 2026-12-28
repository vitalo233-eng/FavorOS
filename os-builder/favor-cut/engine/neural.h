// The networks: more detail in a small picture, new frames between two frames.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <cstdint>
#include <string>

namespace favor {

/// Live is a small network that keeps pace with a running film on weak cards and neural modules.
enum class Detail { Live, Fast, Fine };

/// Folder with the networks; set once by the module.
void setModels(const std::string &folder);
const std::string &modelFolder();
bool haveUpscale();
bool haveMotion();

/// RGBA in, RGBA out of any size. denoise 0…1: how much noise and compression dirt is taken away. strength 0…1: 0 is a plain enlargement.
bool upscale(const uint8_t *in, int w, int h, uint8_t *out, int outW, int outH, Detail detail, float denoise, float strength);

/// The picture at the moment t (0…1) between two frames of the same size. The flow is counted at workW×workH.
bool between(const uint8_t *a, const uint8_t *b, int w, int h, float t, uint8_t *out, int outW, int outH, int workW, int workH);

/// Megapixels of the source that fit into the time on the best card; 0: not measured yet.
double upscaleWithin(Detail detail, double ms);
double motionWithin(double ms);

/// Starting a network for the first time takes a second or two. false: that is going on in the background, show the plain picture meanwhile.
bool upscaleStarted();
bool motionStarted();

} // namespace favor
