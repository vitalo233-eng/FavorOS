# FavorOS Wine

`os-builder/build-wine.sh` builds FavorOS's own Wine: upstream Wine at a pinned tag, plus

* `patches/*.patch` — changes to Wine's own files (applied with `patch -p1` in name order);
* `overlay/` — whole files copied over the Wine tree (new DLLs, or DLLs replaced by code from
  LiberNT / ReactOS).

It installs into `build/wine-favor/opt/wine-stable` (the same place as WineHQ's package);
`fetch-win32-runtime.sh` then takes it instead of WineHQ's build.

## Where the code comes from

| Part | Source | License |
|---|---|---|
| Wine | gitlab.winehq.org/wine/wine, tag in `build-wine.sh` | LGPL-2.1-or-later |
| `overlay/dlls/rstrtmgr` — Restart Manager (Wine: stub) | LiberNT `dll/win32/rstrtmgr` | GPL-3.0-or-later |
| `overlay/include/restartmanager.h` — full Restart Manager definitions | LiberNT `sdk/include/psdk` | GPL-3.0-or-later |
| `patches/0002-appwiz-no-addon-download-dialog` — no «download Wine Mono» window (FavorOS ships the add-ons; set `FAVOROS_ADDON_DIALOG=1` to get it back) | FavorOS | LGPL-2.1-or-later |
| `overlay/dlls/ntoskrnl.exe/favor_kmdf.c` + `patches/0003-ntoskrnl-kmdf-services` — kernel services KMDF and modern drivers need (PoFx, Ex timers, IRP activity ids, MDL/WMI helpers) for Windows drivers of USB devices | FavorOS | LGPL-2.1-or-later |
| `patches/0004-wineusb-favoros-usb-devices` — USB bus for Windows drivers: only devices set to Windows mode in Settings (`usbcore.userspace_ids` / `driver_override`), interfaces claimed, every control request (standard, class, vendor, raw `CONTROL_TRANSFER[_EX]`), isochronous transfers, interface/alternate setting selection, port status/reset/cycle | FavorOS | LGPL-2.1-or-later |
| `patches/0005-winusb-libernt-library` — WinUSB library (Wine: stub) talking to `winusb.sys` of the standard driver set: pipes, policies, control and isochronous transfers, alternate settings | LiberNT `dll/win32/winusb` + `sdk/include/psdk/winusb*.h` | GPL-3.0-or-later |
| `patches/0006-ntoskrnl-usb-driver-helpers` — `IoBuildPartialMdl`, `IoForwardIrpSynchronously`, `IoInvalidateDeviceState` (Wine: stubs), used by usbccgp.sys and hidusb.sys | FavorOS | LGPL-2.1-or-later |
| `patches/0007-hidclass-uhid-bridge` — HID devices on the wineusb bus (Windows mode) also go to `/dev/uhid`, so the whole system sees them; output/feature reports from Linux go back to the Windows minidriver; winebus.sys skips them (`HID_PHYS=favor-windows-driver`) | FavorOS | LGPL-2.1-or-later |
| `patches/0008-ntoskrnl-ndis-ks-services` — kernel services `ndis.sys` and `ks.sys` (LiberNT, standard driver set) import that Wine only stubbed: interlocked lists, rundown protection, `ExQueueWorkItem`, KS object security, device interface registry keys, `KeNumberProcessors`; interrupts and DMA answer "not supported" | FavorOS | LGPL-2.1-or-later |
| `patches/0009-ntoskrnl-portcls-services` — `MmAllocatePagesForMdl`/`MmFreePagesFromMdl` (Wine: always fails / stub) and `KeStallExecutionProcessor` for `portcls.sys` | FavorOS | LGPL-2.1-or-later |
| `patches/0010-ntoskrnl-winusb-link-fixes` — drops `IoBuildPartialMdl`/`IoInvalidateDeviceState` defined twice (0003 and 0006), `NtCreateKey` for `ZwCreateKey`, unused GUID in winusb | FavorOS | LGPL-2.1-or-later |
| `patches/0011-win32u-display-settings-logpixels` — `EnumDisplaySettings` reports the system DPI in `dmLogPixels` (Wine: 0); Bloody WorkShop otherwise says the display scaling changed and asks for a restart | FavorOS | LGPL-2.1-or-later |
| `patches/0012-wineusb-windows-mode-by-node-mode` — a device whose usbfs node is 0666 (set by FavorOS for Windows mode) goes to Windows drivers even without the kernel's `userspace_ids`/`driver_override` | FavorOS | LGPL-2.1-or-later |
| `patches/0013-wineusb-composite-handles-and-rescan` — advertise `USB\COMPOSITE` on multi-interface devices so `usbccgp.sys` splits functions and builds per-function configuration descriptors, return non-NULL `ConfigurationHandle`/`InterfaceHandle` in `SELECT_CONFIGURATION`/`SELECT_INTERFACE` (required by `hidusb.sys`), and rescan Windows-mode devices in `usb_main_loop` so Settings toggles work live | FavorOS | LGPL-2.1-or-later |
| `patches/0014-hidclass-uhid-bridge-status-and-filter` — treat `HIDP_STATUS_SUCCESS` (`0x00110000`) as success when saving the report descriptor for the `/dev/uhid` bridge, and skip `\Driver\winehid` so Linux-mode USB input devices mirrored by `winebus.sys` are not bridged back to `/dev/uhid` | FavorOS | LGPL-2.1-or-later |
| `patches/0015-ntoskrnl-dllinitialize-and-ndis6-helpers` — invoke `DllInitialize` bottom-up on imported kernel export drivers (`.sys`) when `ntoskrnl.exe` loads a driver (fixing uninitialized `ndis.sys` lists and initializing `wdfldr.sys`, `ks.sys`, `portcls.sys`), match `\Registry\Machine\System\CurrentControlSet\Services\` case-insensitively in `open_driver`, and add NDIS 6.20 helpers (`IoConnectInterruptEx`, `KeGetProcessorIndexFromNumber`, `KeGetProcessorNumberFromIndex`, `KeQueryLogicalProcessorRelationship`) | FavorOS | LGPL-2.1-or-later |
| `patches/0016-newdev-implement-diinstalldriver` — implement `DiInstallDriverA/W` (staging via `SetupCopyOEMInfW` and installing onto matching PnP devices), `DiInstallDevice`, `InstallSelectedDriver`, `DiUninstallDriverA/W`, and case-insensitive hardware ID matching in `UpdateDriverForPlugAndPlayDevicesW` | FavorOS | LGPL-2.1-or-later |
| `overlay/dlls/windows.web.http` + `overlay/include/windows.web.http.idl` + `overlay/include/windows.security.cryptography.certificates.idl` + `patches/0017-windows-web-http-winrt` — `Windows.Web.Http` WinRT runtime (`HttpClient`, `HttpRequestMessage`, `HttpMethod`, `HttpBaseProtocolFilter`, HTTP headers over WinHTTP; Wine: missing) | LiberNT `dll/win32/windows.web.http` + `sdk/include/psdk` | GPL-3.0-or-later |
| `patches/0018-explorer-systray-favor-notify` — forward Windows tray balloon notifications (`Shell_NotifyIcon` `NIF_INFO`) from `explorer.exe` to FavorOS's native notification daemon (`/usr/bin/favor-ctl notify`) | FavorOS | LGPL-2.1-or-later |
| `patches/0019-explorer-systray-window-title` — mirror tray icon tooltip / owning app title onto `icon->window` via `SetWindowTextW` so XEmbed system trays (`favor-tray`) show the real Windows app name and tooltip instead of `"explorer.exe"` | FavorOS | LGPL-2.1-or-later |
| `overlay/dlls/windows.data.pdf` + `overlay/dlls/windows.system.profile.systemid` + `overlay/include/windows.data.pdf.interop.idl` + `patches/0020-libernt-pdf-and-systemid-winrt` — `Windows.Data.Pdf` (`PdfCreateRenderer`, Wine: missing) and enhanced `Windows.System.Profile` (`AnalyticsInfo`, `WindowsIntegrityPolicy`, `SystemIdentification`) | LiberNT `dll/win32/windows.data.pdf` & `windows.system.profile.systemid` | GPL-3.0-or-later |
| `patches/0021-comdlg32-favor-picker-native-dialogs` — Open / Save / folder dialogs (`GetOpenFileName`, `GetSaveFileName` A/W, `IFileOpenDialog`/`IFileSaveDialog`) show the FavorOS file chooser `favor-picker` (filters, default extension, start folder, multi-select); programs with hook procedures, templates or `IFileDialogCustomize` controls keep Wine's dialog; `FAVOROS_NATIVE_DIALOGS=0` turns it off | FavorOS | LGPL-2.1-or-later |
| `patches/0001-ntdll-server-file-process-ids` — which processes hold a file open (`FileProcessIdsUsingFileInformation`, used by the Restart Manager and installers) | FavorOS | LGPL-2.1-or-later |

Wine's LGPL allows combining with GPL-3.0 code; the DLLs taken from LiberNT stay GPL-3.0-or-later
(as does FavorOS). Every file taken from elsewhere keeps its original header and gets a note on
what was changed.
