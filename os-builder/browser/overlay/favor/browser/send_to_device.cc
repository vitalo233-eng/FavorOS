// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/send_to_device.h"

#include <unistd.h>

#include <string>
#include <utility>
#include <vector>

#include "base/functional/bind.h"
#include "base/process/kill.h"
#include "base/process/launch.h"
#include "base/task/thread_pool.h"
#include "url/gurl.h"

namespace favor {

namespace {

constexpr char kProgram[] = "/usr/bin/favor-share";

void Launch(const std::string& url) {
  base::Process process =
      base::LaunchProcess(std::vector<std::string>{kProgram, url}, {});
  if (process.IsValid()) {
    base::EnsureProcessGetsReaped(std::move(process));
  }
}

}  // namespace

bool CanSendToDevice(const GURL& url) {
  // One look at a system folder, once.
  static const bool installed = access(kProgram, X_OK) == 0;
  return installed && url.is_valid() && url.SchemeIsHTTPOrHTTPS();
}

void SendToDevice(const GURL& url) {
  if (!CanSendToDevice(url)) {
    return;
  }
  // A password written into the address stays here.
  GURL::Replacements without;
  without.ClearUsername();
  without.ClearPassword();
  base::ThreadPool::PostTask(
      FROM_HERE,
      {base::MayBlock(), base::TaskPriority::USER_BLOCKING},
      base::BindOnce(&Launch, url.ReplaceComponents(without).spec()));
}

}  // namespace favor
