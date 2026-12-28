// What Favor Cut may use of the machine: the choice made on the Hardware page of the settings.
// SPDX-License-Identifier: GPL-3.0-or-later
#pragma once
#include <string>
#include <vector>

namespace favor {

struct Hardware {
    std::vector<int> cpus;         // empty: all
    std::vector<std::string> gpus; // keys of the cards that are switched off
    bool npu = true;

    bool allows(const std::string &gpu) const;
};

/// ~/.config/favor-cut-hardware (FAVOR_CUT_HARDWARE names another file). Read again when the file changes.
Hardware hardware();
/// Grows with every change of the file.
int hardwareRevision();
/// Threads that make sense with the chosen cores.
int cpuCount();

} // namespace favor
