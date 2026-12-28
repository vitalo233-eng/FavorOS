// SPDX-License-Identifier: GPL-3.0-or-later
#include "hardware.h"
#include <algorithm>
#include <cstdlib>
#include <fstream>
#include <mutex>
#include <sstream>
#include <sys/stat.h>
#include <thread>

namespace favor {

namespace {
std::mutex lock;
Hardware now;
timespec seen{-1, 0};
int revision = 0;

std::string path()
{
    if (const char *f = getenv("FAVOR_CUT_HARDWARE")) return f;
    if (const char *c = getenv("XDG_CONFIG_HOME")) return std::string(c) + "/favor-cut-hardware";
    const char *h = getenv("HOME");
    return std::string(h ? h : "/") + "/.config/favor-cut-hardware";
}

void refresh()
{
    struct stat st{};
    const std::string file = path();
    if (stat(file.c_str(), &st) != 0) st.st_mtim = {0, 0};
    if (st.st_mtim.tv_sec == seen.tv_sec && st.st_mtim.tv_nsec == seen.tv_nsec) return;
    seen = st.st_mtim;
    ++revision;
    now = Hardware();
    std::ifstream in(file);
    std::string line;
    while (std::getline(in, line)) {
        const auto eq = line.find('=');
        if (eq == std::string::npos) continue;
        const std::string key = line.substr(0, eq);
        std::stringstream values(line.substr(eq + 1));
        std::string v;
        while (std::getline(values, v, ',')) {
            if (v.empty()) continue;
            if (key == "cpus") now.cpus.push_back(atoi(v.c_str()));
            else if (key == "gpus-off") now.gpus.push_back(v);
            else if (key == "npu") now.npu = v != "0";
        }
    }
}
} // namespace

bool Hardware::allows(const std::string &gpu) const
{
    return std::find(gpus.begin(), gpus.end(), gpu) == gpus.end();
}

Hardware hardware()
{
    std::lock_guard<std::mutex> g(lock);
    refresh();
    return now;
}

int hardwareRevision()
{
    std::lock_guard<std::mutex> g(lock);
    refresh();
    return revision;
}

int cpuCount()
{
    const int all = std::max(1u, std::thread::hardware_concurrency());
    const int chosen = int(hardware().cpus.size());
    return chosen > 0 ? std::min(all, chosen) : all;
}

} // namespace favor
