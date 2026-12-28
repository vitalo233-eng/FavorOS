// The neural module of the machine, when there is one and the user allows it.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <condition_variable>
#include <cstdint>
#include <memory>
#include <mutex>
#include <string>

namespace favor {

class Npu
{
public:
    static Npu &get();
    /// What is in the machine: "Hexagon v79"…; empty when nothing was found.
    std::string name();
    /// Why it cannot compute though it is there; empty when it can.
    std::string trouble();
    /// Found, able to compute and switched on.
    bool ready();
    /// RGBA in, RGBA out of any size, by the small network. false: another device has to do it.
    bool upscale(const uint8_t *in, int w, int h, uint8_t *out, int outW, int outH, float strength);

    /// Milliseconds until a picture of so many megapixels would be ready, the ones before it included; 0: not measured yet.
    double wait(double megapixels);
    /// Megapixels it does within the time; 0: not measured yet.
    double within(double ms);

    /// The way to the module.
    class Link;
    struct Said {
        double ms = 0;      // counting alone
        int threads = 0;
        double mhz = 0;
    };
    Said last();

private:
    Npu();
    ~Npu();
    void look();
    std::mutex m_lock;
    std::unique_ptr<Link> m_link;
    std::string m_name, m_trouble;
    std::mutex m_plan;
    std::condition_variable m_free;
    double m_planned = 0;                // ms of the module's own time handed out and not finished
    double m_speed = 0, m_counting = 0;  // ms for a megapixel: from picture to picture, in the module alone
    int m_fails = 0;
    Said m_last;
};

} // namespace favor
