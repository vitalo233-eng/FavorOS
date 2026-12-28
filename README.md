<div align="center">

<img src="assets/brand/favoros-mark.svg" width="88" alt="FavorOS">

# FavorOS

An operating system on the Linux kernel that runs Windows and Linux applications side by side.

[![CI](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml/badge.svg)](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0-0ea5e9)](LICENSE)

Current release: **0.7 "Uno"** · [Download](https://favoros.pp.ua)

<img src="docs/readme/desktop.png" width="860" alt="FavorOS desktop">

</div>

## Overview

FavorOS is a standalone OS with its own compositor, shell, applications and installer, written
in Rust (Smithay, Slint).

- **Windows applications.** `.exe` files run directly; Wine is part of the system. Single `C:\`
  drive, drive letters, automatic DXVK / VKD3D-Proton / `ntsync` selection from PE analysis.
- **Linux applications.** `apt`, `dnf`, `pacman`, AUR, `.deb` and `.rpm` install into hidden
  distribution containers. Applications appear in the menu, their services start automatically,
  unused containers are removed.
- **Desktop.** Frosted-glass windows (Mica, Acrylic), animated wallpapers, window and dock
  animations, hot corners, night light.
- **Applications.** Files, Settings, Terminal, Store, System Monitor, Viewer, Text, Calculator,
  PDF, Media, Screen Recorder, Firewall. 47 languages.
- **Updates.** Atomic over-the-air root filesystem updates from favoros.pp.ua, signature
  and SHA-256 verification, automatic rollback.
- **Installer.** Single disk or RAID 0/1/5/10, UEFI, Ventoy-compatible ISO.

<div align="center">
<img src="docs/readme/about-uno.png" width="420" alt="About">
<img src="docs/readme/quick-settings-light.png" width="420" alt="Quick settings">
<br>
<img src="docs/files/01-icons-dark.png" width="420" alt="Files">
<img src="docs/settings/06-appearance-dark.png" width="420" alt="Settings">
</div>

## About this repository

This is the source code of FavorOS as it is being developed: the state between releases can have unfinished parts.
Ready builds for people are published only on [favoros.pp.ua](https://favoros.pp.ua).

Favor Link, Support, the accounts and the servers behind them are services of FavorOS and are not part of this
repository; small stand-ins take their place, so that the system builds without them. The video editor lives in
[FavorCut](https://github.com/vitalo233-eng/FavorCut). Sources and licences of parts from other projects: [NOTICE](NOTICE),
[Wine](os-builder/wine/README.md), [Xodus](os-builder/xodus/README.md).

## Installation

1. Download `favoros-<version>-x86_64.iso` from [favoros.pp.ua](https://favoros.pp.ua).
2. Copy it to a [Ventoy](https://www.ventoy.net) drive or write it directly:
   ```bash
   sudo dd if=favoros-<version>-x86_64.iso of=/dev/sdX bs=4M status=progress oflag=sync
   ```
3. Boot from the drive (UEFI) and run the installer.

Installed systems update from **Settings → Updates** or `favor update --apply`.

## Versioning

`RELEASE.FIXES.BUILD`. Each release has a name: 0.6 "Uno", then "Dos", "Tres", etc. The build
number increments with every image build (`release.env`, `tools/version.sh`).

## Building

Requirements: Rust (stable), `pkg-config`, Wayland, libinput, libseat, GBM, DRM and pixman
development packages (see [`ci.yml`](.github/workflows/ci.yml)), `mmdebstrap`, `bubblewrap`, `gcc-mingw-w64`.
Programs and libraries of the image come from an Ubuntu root made from
[`packages.txt`](os-builder/packages.txt), not from the build machine; the arm64 image
(`os-builder/arm64/build.sh`) uses the same scripts and the same list.

```bash
cargo test --workspace
./os-builder/fetch-win32-runtime.sh      # Wine, DXVK, VKD3D
./os-builder/build-all.sh                # drivers, kernel, root filesystem and ISO
./os-builder/compare-images.sh PC.sqsh ARM.sqsh   # both images hold the same system
```

Output: `build/favoros-<version>-x86_64.iso`. VM testing: [`tools/qa`](tools/qa/README.md).

## Layout

| Path | Contents |
|---|---|
| `crates/favor-comp` | Wayland compositor and built-in shell |
| `crates/favor-shell`, `favor-ui` | Panel, dock, quick settings, shared UI components |
| `crates/favor-settings`, `favor-files`, `favor-terminal`, … | System applications |
| `crates/favor-box` | Distribution containers |
| `crates/favor-exec`, `favor-pe`, `favor-compat`, `favor-sysroot`, `favor-volumed` | Windows application support |
| `crates/favor-init`, `favor-svc`, `favor-install` | PID 1, service manager, installer |
| `kernel/` | `binfmt_pe` and `favor_nt` kernel modules |
| `os-builder/` | Kernel, drivers, image and ISO build scripts |
| `i18n/` | Translations |

## License

GPL-3.0 ([LICENSE](LICENSE)); kernel modules GPL-2.0 ([LICENSE-KERNEL](LICENSE-KERNEL)).
