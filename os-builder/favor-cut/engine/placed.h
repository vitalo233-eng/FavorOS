// A network that runs on a graphics card or on the processor, wherever it is done sooner on this very machine.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include "network.h"
#include <atomic>
#include <functional>
#include <map>

namespace favor {

class Placed
{
public:
    using In = std::vector<std::pair<const char *, ncnn::Mat>>;
    /// kind: its name for the pool. weights: gives the bytes of the .bin; the file of the same name when empty.
    Placed(std::string kind, std::string file, std::function<std::string()> weights = {});
    /// Tries both places with this input. wait: until that is over; else it goes on in the background and false is the answer meanwhile.
    bool ready(const std::function<In()> &sample, double megapixels, const char *out, bool wait);
    bool run(const In &in, const std::vector<const char *> &names, std::vector<ncnn::Mat> &out, double megapixels);
    /// The same work as this one, with other weights: it need not be measured.
    void like(const Placed &other);
    /// Megapixels that fit into the time; 0: not measured yet.
    double within(double ms);

private:
    struct Net;
    bool recall();
    void remember();
    Net *load(const Gpu *gpu);
    bool runOn(const Gpu *gpu, const In &in, const std::vector<const char *> &names, std::vector<ncnn::Mat> &out);
    std::string m_kind, m_file;
    std::function<std::string()> m_weights;
    std::mutex m_loading, m_measuring;
    std::map<std::string, std::shared_ptr<Net>> m_nets;
    std::atomic<int> m_state{0}, m_busy{0};
    std::atomic<double> m_slow{0}; // of the processor, ms for a megapixel
};

class DepthMemory;
/// How near everything is, 1 the nearest, in a small picture; the picture itself in the three planes behind.
bool distances(const uint8_t *rgba, int w, int h, DepthMemory &memory, int position, int again, ncnn::Mat &map);

/// A frame made smaller, as three planes 0…1 (or 0…255, blue first, when that is what the network has learned).
ncnn::Mat shrunk(const uint8_t *rgba, int w, int h, int nw, int nh, bool bgr255 = false);

} // namespace favor
