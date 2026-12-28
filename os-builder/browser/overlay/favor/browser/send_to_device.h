// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_SEND_TO_DEVICE_H_
#define FAVOR_BROWSER_SEND_TO_DEVICE_H_

class GURL;

namespace favor {

// "Send to your device" of Chromium without its account: the Share window of
// FavorOS (crates/favor-share) sends the link over Device Link.
bool CanSendToDevice(const GURL& url);
void SendToDevice(const GURL& url);

}  // namespace favor

#endif  // FAVOR_BROWSER_SEND_TO_DEVICE_H_
