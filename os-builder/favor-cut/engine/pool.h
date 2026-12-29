// The cards of the machine and the sharing of work between them.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <atomic>
#include <condition_variable>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

namespace ncnn {
class VulkanDevice;
}

namespace favor {

struct Gpu {
    int index = 0;            // of ncnn
    std::string key;          // vendor:device:number, the same between starts
    std::string name;
    bool discrete = false;
    bool software = false;
    int slots = 1;            // frames it works on at once
    double memory = 0;        // MiB
    ncnn::VulkanDevice *device = nullptr;

    // Guarded by the pool.
    int busy = 0;
    double planned = 0;       // ms of work handed out and not finished
    bool broken = false;
    std::map<std::string, double> speed; // kind of work → ms for a megapixel
};

/// Gives every piece of work to the card that will finish it first, by the speeds measured on the way.
/// A slow card gets work only when the fast ones are so busy that it still finishes earlier: it never holds up the film.
class Pool
{
public:
    static Pool &get();
    /// The cards the user allows; empty when there is nothing to compute on.
    std::vector<Gpu *> cards();
    /// Runs on the best card; the next one is tried when a card fails. false: no card could do it.
    bool run(const std::string &kind, double megapixels, const std::function<bool(Gpu &)> &work);
    /// Megapixels of this kind of work that the best card does within the time; 0: not measured yet.
    double within(const std::string &kind, double ms);
    /// Milliseconds until the best card would have it done, the work before it included; 0: no card or not measured yet.
    double wait(const std::string &kind, double megapixels);
    double speedOf(const Gpu &gpu, const std::string &kind);
    /// A guess for work that was not measured on a card yet, from work of the same nature.
    void set(const Gpu &gpu, const std::string &kind, double msForMegapixel);
    void guess(const std::string &kind, const std::string &from, double times);

private:
    Pool();
    std::mutex m_lock;
    std::condition_variable m_free;
    std::vector<std::unique_ptr<Gpu>> m_all;
};

} // namespace favor
