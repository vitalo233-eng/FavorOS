// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#ifndef FAVOR_BROWSER_SYSTEM_STATE_H_
#define FAVOR_BROWSER_SYSTEM_STATE_H_

#include "base/callback_list.h"
#include "base/functional/callback.h"
#include "base/memory/raw_ptr.h"
#include "base/memory/scoped_refptr.h"
#include "base/memory/weak_ptr.h"
#include "base/no_destructor.h"
#include "components/dbus/utils/call_method.h"
#include "components/dbus/utils/connect_to_signal.h"
#include "components/dbus/utils/variant.h"

namespace dbus {
class Bus;
class ObjectProxy;
}  // namespace dbus

namespace favor {

// What the system tells programs about itself: tablet mode, through the
// settings portal (namespace ua.pp.favoros.desktop, crates/favor-portal).
// Colours, dark mode and animations come the way every GTK program gets them.
class SystemState {
 public:
  static SystemState* Get();

  SystemState(const SystemState&) = delete;
  SystemState& operator=(const SystemState&) = delete;

  // Starts listening. On other systems nothing answers and it stays a desktop.
  void Start();

  bool tablet_mode() const { return tablet_mode_; }

  base::CallbackListSubscription OnChange(base::RepeatingClosure callback);

  void SetTabletModeForTesting(bool on) { SetTabletMode(on); }

 private:
  friend class base::NoDestructor<SystemState>;

  SystemState();
  ~SystemState();

  void OnPortalReady(uint32_t version);
  void OnRead(dbus_utils::CallMethodResultSig<"v"> result);
  void OnChanged(dbus_utils::ConnectToSignalResultSig<"ssv"> result);
  void SetTabletMode(bool on);

  bool tablet_mode_ = false;
  scoped_refptr<dbus::Bus> bus_;
  raw_ptr<dbus::ObjectProxy> proxy_ = nullptr;
  base::RepeatingClosureList callbacks_;
  base::WeakPtrFactory<SystemState> weak_factory_{this};
};

}  // namespace favor

#endif  // FAVOR_BROWSER_SYSTEM_STATE_H_
