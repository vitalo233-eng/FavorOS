// Copyright 2026 The FavorOS Authors
// Use of this source code is governed by the license of FavorOS.

#include "favor/browser/system_state.h"

#include <string>
#include <utility>

#include "base/functional/bind.h"
#include "base/functional/callback_helpers.h"
#include "components/dbus/thread_linux/dbus_thread_linux.h"
#include "components/dbus/xdg/portal.h"
#include "dbus/bus.h"
#include "dbus/object_path.h"
#include "dbus/object_proxy.h"
#include "ui/base/pointer/touch_ui_controller.h"

namespace favor {

namespace {

constexpr char kService[] = "org.freedesktop.portal.Desktop";
constexpr char kPath[] = "/org/freedesktop/portal/desktop";
constexpr char kInterface[] = "org.freedesktop.portal.Settings";
constexpr char kNamespace[] = "ua.pp.favoros.desktop";
constexpr char kTabletMode[] = "tablet-mode";

}  // namespace

// static
SystemState* SystemState::Get() {
  static base::NoDestructor<SystemState> state;
  return state.get();
}

SystemState::SystemState() = default;
SystemState::~SystemState() = default;

void SystemState::Start() {
  if (bus_) {
    return;
  }
  bus_ = dbus_thread_linux::GetSharedSessionBus();
  proxy_ = bus_->GetObjectProxy(kService, dbus::ObjectPath(kPath));
  dbus_xdg::RequestXdgDesktopPortal(
      bus_.get(), kInterface,
      base::BindOnce(&SystemState::OnPortalReady, weak_factory_.GetWeakPtr()));
}

base::CallbackListSubscription SystemState::OnChange(
    base::RepeatingClosure callback) {
  return callbacks_.Add(std::move(callback));
}

void SystemState::OnPortalReady(uint32_t version) {
  if (version == 0) {
    return;
  }
  dbus_utils::ConnectToSignal<"ssv">(
      proxy_, kInterface, "SettingChanged",
      base::BindRepeating(&SystemState::OnChanged, weak_factory_.GetWeakPtr()),
      base::DoNothing());
  dbus_utils::CallMethod<"ss", "v">(
      proxy_, kInterface, "Read",
      base::BindOnce(&SystemState::OnRead, weak_factory_.GetWeakPtr()),
      kNamespace, kTabletMode);
}

void SystemState::OnRead(dbus_utils::CallMethodResultSig<"v"> result) {
  if (!result.has_value()) {
    return;
  }
  auto& [outer] = result.value();
  // Read() wraps its answer in one more variant.
  if (auto inner = std::move(outer).Take<dbus_utils::Variant>()) {
    if (auto on = std::move(*inner).Take<bool>()) {
      SetTabletMode(*on);
    }
  }
}

void SystemState::OnChanged(dbus_utils::ConnectToSignalResultSig<"ssv"> result) {
  if (!result.has_value()) {
    return;
  }
  auto& [space, key, value] = result.value();
  if (space != kNamespace || key != kTabletMode) {
    return;
  }
  if (auto on = std::move(value).Take<bool>()) {
    SetTabletMode(*on);
  }
}

void SystemState::SetTabletMode(bool on) {
  if (tablet_mode_ == on) {
    return;
  }
  tablet_mode_ = on;
  // Tabs, buttons and menus of the desktop interface get the size of a finger.
  ui::TouchUiController::Get()->OnTabletModeToggled(on);
  callbacks_.Notify();
}

}  // namespace favor
