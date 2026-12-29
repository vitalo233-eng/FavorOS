// A voice without the noise around it: DeepFilterNet3 (H. Schröter and others, MIT or Apache-2.0), run ten milliseconds at a time.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <memory>

namespace favor {
class Voice {
public:
    Voice();
    ~Voice();
    static bool ready();
    /// The sound comes out this many samples late.
    static constexpr int late = 1920;
    /// In place, any number of samples of one channel; keep: how much of the sound as it was stays, 0…1.
    void run(float *x, int n, int step, float keep);
    void reset();
    bool begun() const;
    /// Goes on from where the other one is.
    void like(const Voice &other);
    /// One step of the network alone: 32 levels and 96 pairs in, 32 gains and 96×5 pairs out.
    void think(const float *levels, const float *spectrum, float *gains, float *filter);

private:
    struct Private;
    std::unique_ptr<Private> d;
};
} // namespace favor
