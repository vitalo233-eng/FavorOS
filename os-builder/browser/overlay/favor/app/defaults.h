// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_APP_DEFAULTS_H_
#define FAVOR_APP_DEFAULTS_H_

namespace base {
class CommandLine;
}

class PrefRegistrySimple;

namespace favor {

// Features of Chromium that are on or off in FavorOS from the start. What the
// person gave on the command line or in chrome://flags wins.
void ApplyDefaultFeatures(base::CommandLine& command_line);

// Settings of a new profile. Every one of them can be changed in the browser.
void SetDefaultPreferences(PrefRegistrySimple* registry);

}  // namespace favor

#endif  // FAVOR_APP_DEFAULTS_H_
