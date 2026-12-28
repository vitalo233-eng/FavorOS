// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_DOWNLOAD_NOTICE_H_
#define FAVOR_BROWSER_DOWNLOAD_NOTICE_H_

#include <optional>
#include <string>

#include "base/memory/raw_ptr.h"
#include "base/memory/weak_ptr.h"
#include "components/download/content/public/all_download_item_notifier.h"

class Profile;

namespace favor {

// Tells through the system that a file has arrived when the person has left
// the browser: its own bubble is not seen from another window.
class DownloadNotice : public download::AllDownloadItemNotifier::Observer {
 public:
  DownloadNotice(Profile* profile, content::DownloadManager* manager);
  DownloadNotice(const DownloadNotice&) = delete;
  DownloadNotice& operator=(const DownloadNotice&) = delete;
  ~DownloadNotice() override;

  // download::AllDownloadItemNotifier::Observer:
  void OnDownloadUpdated(content::DownloadManager* manager,
                         download::DownloadItem* item) override;

 private:
  void OnClick(const std::string& guid, std::optional<int> button);

  const raw_ptr<Profile> profile_;
  download::AllDownloadItemNotifier notifier_;
  base::WeakPtrFactory<DownloadNotice> weak_factory_{this};
};

}  // namespace favor

#endif  // FAVOR_BROWSER_DOWNLOAD_NOTICE_H_
