// favor-cut-hardware: what this machine can compute on, as JSON for the settings page. With "measure", how fast.
// Apart from the editor, so that a bad driver of a card cannot take the editor down.
// SPDX-License-Identifier: GPL-3.0-or-later
#include "hardware.h"
#include "neural.h"
#include "npu.h"
#include "pool.h"
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <unistd.h>
#include <vector>

using namespace favor;

static std::string inQuotes(const std::string &s)
{
    std::string r = "\"";
    for (char c : s) {
        if (c == '"' || c == '\\') r += '\\';
        if (static_cast<unsigned char>(c) >= 32) r += c;
    }
    return r + "\"";
}

template<typename F> static double best(F work)
{
    double ms = 0;
    // A slow card is not asked four times: the person is waiting.
    for (int i = 0; i < (ms > 400 ? 2 : 4); ++i) {
        const auto t = std::chrono::steady_clock::now();
        if (!work()) return 0;
        const double now = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t).count();
        if (i == 1 || (i > 1 && now < ms)) ms = now;
    }
    return ms;
}

int main(int argc, char **argv)
{
    const bool measure = argc > 1 && !strcmp(argv[1], "measure");
    const char *models = getenv("FAVOR_CUT_MODELS");
    char self[4096] = "";
    if (readlink("/proc/self/exe", self, sizeof self - 1) <= 0) self[0] = 0;
    const std::string here(self);
    setModels(models ? models : here.substr(0, here.rfind('/')) + "/../share/mlt-7/favor");
    const int w = measure && argc > 3 ? atoi(argv[2]) : 640, h = measure && argc > 3 ? atoi(argv[3]) : 360;
    std::string out = "{\"gpus\":[";
    bool first = true;
    for (Gpu *gpu : Pool::get().cards()) {
        if (gpu->software) continue;
        out += (first ? "" : ",") + ("{\"key\":" + inQuotes(gpu->key)) + ",\"name\":" + inQuotes(gpu->name) + ",\"discrete\":" + (gpu->discrete ? "true" : "false")
            + ",\"memory\":" + std::to_string(int(gpu->memory));
        first = false;
        if (measure) {
            setenv("FAVOR_CUT_GPU", gpu->key.c_str(), 1);
            std::vector<uint8_t> a(size_t(w) * h * 4), b(a.size()), big(a.size() * 16);
            for (size_t i = 0; i < a.size(); ++i) {
                a[i] = uint8_t(i % 251);
                b[i] = uint8_t((i + 16) % 251);
            }
            const double live = best([&] { return upscale(a.data(), w, h, big.data(), w * 4, h * 4, Detail::Live, 0, 1); });
            const double fast = best([&] { return upscale(a.data(), w, h, big.data(), w * 4, h * 4, Detail::Fast, 0, 1); });
            const double fine = best([&] { return upscale(a.data(), w, h, big.data(), w * 4, h * 4, Detail::Fine, 0.5f, 1); });
            const double motion = best([&] { return between(a.data(), b.data(), w, h, 0.5f, big.data(), w, h, w, h); });
            char text[160];
            snprintf(text, sizeof text, ",\"live\":%.1f,\"fast\":%.1f,\"fine\":%.1f,\"motion\":%.1f", live, fast, fine, motion);
            out += text;
            unsetenv("FAVOR_CUT_GPU");
        }
        out += "}";
    }
    Npu &npu = Npu::get();
    out += "],\"npu\":{\"name\":" + inQuotes(npu.name()) + ",\"trouble\":" + inQuotes(npu.trouble());
    if (measure && npu.ready()) {
        std::vector<uint8_t> a(size_t(w) * h * 4), big(a.size() * 16);
        // Smooth, sharp and noisy parts, so that every way through the network is walked.
        uint32_t noise = 1;
        for (int y = 0; y < h; ++y)
            for (int x = 0; x < w * 4; ++x) {
                noise = noise * 1664525 + 1013904223;
                const int part = (x / 4 + y) / 64 % 4;
                a[size_t(y) * w * 4 + x] = uint8_t(part == 0 ? (x + y) / 4 : part == 1 ? ((x / 4 / 3 + y / 5) % 2 ? 255 : 0) : part == 2 ? noise >> 24 : (x * y) >> 6);
            }
        const double live = best([&] { return npu.upscale(a.data(), w, h, big.data(), w * 4, h * 4, 1); });
        // The same number on every machine, or the module counts wrong.
        uint64_t sum = 1469598103934665603u;
        for (uint8_t v : big) sum = (sum ^ v) * 1099511628211u;
        char text[160];
        snprintf(text, sizeof text, ",\"live\":%.1f,\"inside\":%.1f,\"threads\":%d,\"mhz\":%.0f,\"sum\":\"%016llx\"", live, npu.last().ms, npu.last().threads, npu.last().mhz,
                 static_cast<unsigned long long>(sum));
        out += text;
    }
    out += "}}";
    puts(out.c_str());
    fflush(stdout);
    // Without the drivers' own farewells, some of which crash.
    _Exit(0);
}
