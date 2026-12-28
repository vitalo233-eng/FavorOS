// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/download_notice.h"

#include <memory>
#include <optional>
#include <string>

#include "base/functional/bind.h"
#include "base/supports_user_data.h"
#include "chrome/browser/notifications/notification_display_service.h"
#include "chrome/browser/notifications/notification_display_service_factory.h"
#include "chrome/browser/profiles/profile.h"
#include "chrome/browser/ui/browser_window/public/browser_window_interface.h"
#include "chrome/browser/ui/browser_window/public/browser_window_interface_iterator.h"
#include "chrome/grit/generated_resources.h"
#include "components/download/public/common/download_item.h"
#include "content/public/browser/download_manager.h"
#include "ui/base/base_window.h"
#include "ui/base/l10n/l10n_util.h"
#include "ui/base/models/image_model.h"
#include "ui/message_center/public/cpp/notification.h"
#include "url/gurl.h"

namespace favor {

namespace {

constexpr char kTold[] = "favor_download_told";

bool BrowserIsInFront() {
  BrowserWindowInterface* window =
      GetLastActiveBrowserWindowInterfaceWithAnyProfile();
  // A minimized window may still count as active.
  return window && window->IsActive() && !window->GetWindow()->IsMinimized();
}

}  // namespace

DownloadNotice::DownloadNotice(Profile* profile,
                               content::DownloadManager* manager)
    : profile_(profile), notifier_(manager, this) {}

DownloadNotice::~DownloadNotice() = default;

void DownloadNotice::OnDownloadUpdated(content::DownloadManager* manager,
                                       download::DownloadItem* item) {
  if (item->GetState() != download::DownloadItem::COMPLETE ||
      item->IsTransient() || item->IsTemporary() || item->GetUserData(kTold)) {
    return;
  }
  item->SetUserData(kTold, std::make_unique<base::SupportsUserData::Data>());
  // Opened by itself when done, or in the past before this start.
  if (item->GetOpenWhenComplete() || item->GetAutoOpened() ||
      item->GetDownloadCreationType() ==
          download::DownloadItem::TYPE_HISTORY_IMPORT ||
      BrowserIsInFront()) {
    return;
  }
  message_center::RichNotificationData data;
  data.buttons.emplace_back(
      l10n_util::GetStringUTF16(IDS_DOWNLOAD_NOTIFICATION_LABEL_OPEN));
  data.buttons.emplace_back(l10n_util::GetStringUTF16(IDS_DOWNLOAD_LINK_SHOW));
  message_center::Notification notice(
      message_center::NOTIFICATION_TYPE_SIMPLE,
      "favor-download-" + item->GetGuid(),
      l10n_util::GetStringUTF16(IDS_DOWNLOAD_STATUS_COMPLETE_TITLE),
      item->GetFileNameToReportUser().LossyDisplayName(), ui::ImageModel(),
      std::u16string(), GURL(),
      message_center::NotifierId(message_center::NotifierType::SYSTEM_COMPONENT,
                                 "favor.download"),
      data,
      base::MakeRefCounted<message_center::HandleNotificationClickDelegate>(
          base::BindRepeating(&DownloadNotice::OnClick,
                              weak_factory_.GetWeakPtr(), item->GetGuid())));
  NotificationDisplayServiceFactory::GetForProfile(profile_)->Display(
      NotificationHandler::Type::TRANSIENT, notice, /*metadata=*/nullptr);
}

void DownloadNotice::OnClick(const std::string& guid,
                             std::optional<int> button) {
  content::DownloadManager* manager = notifier_.GetManager();
  download::DownloadItem* item =
      manager ? manager->GetDownloadByGuid(guid) : nullptr;
  if (!item) {
    return;
  }
  // The body and the first button open the file.
  if (button.value_or(0) == 1) {
    item->ShowDownloadInShell();
  } else {
    item->OpenDownload();
  }
}

}  // namespace favor
