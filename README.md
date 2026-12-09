<div align="center">

<img src="assets/brand/favoros-mark.svg" width="88" alt="FavorOS">

# FavorOS

An operating system on the Linux kernel that runs Windows and Linux applications side by side.

[![Release](https://img.shields.io/github/v/release/vitalo233-eng/FavorOS?color=38bdf8)](https://github.com/vitalo233-eng/FavorOS/releases/latest)
[![CI](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml/badge.svg)](https://github.com/vitalo233-eng/FavorOS/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0-0ea5e9)](LICENSE)

Current release: **0.6 "Uno"** · [Release notes](docs/releases/v0.6.2.md) · [Download](https://github.com/vitalo233-eng/FavorOS/releases/latest)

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
- **Updates.** Atomic over-the-air root filesystem updates from GitHub Releases, SHA-256
  verification, automatic rollback.
- **Installer.** Single disk or RAID 0/1/5/10, UEFI, Ventoy-compatible ISO.

<div align="center">
<img src="docs/readme/about-uno.png" width="420" alt="About">
<img src="docs/readme/quick-settings-light.png" width="420" alt="Quick settings">
<br>
<img src="docs/files/01-icons-dark.png" width="420" alt="Files">
<img src="docs/settings/06-appearance-dark.png" width="420" alt="Settings">
</div>

## Installation

1. Download `favoros-<version>-x86_64.iso` from the [latest release](https://github.com/vitalo233-eng/FavorOS/releases/latest).
2. Copy it to a [Ventoy](https://www.ventoy.net) drive or write it directly:
   ```bash
   sudo dd if=favoros-0.6.2-x86_64.iso of=/dev/sdX bs=4M status=progress oflag=sync
   ```
3. Boot from the drive (UEFI) and run the installer.

Installed systems update from **Settings → Updates** or `favor update --apply`.

## Versioning

`RELEASE.FIXES.BUILD`. Each release has a name: 0.6 "Uno", then "Dos", "Tres", etc. The build
number increments with every image build (`release.env`, `tools/version.sh`).

## Building

Requirements: Rust (stable), `pkg-config`, Wayland, libinput, libseat, GBM, DRM and pixman
development packages (see [`ci.yml`](.github/workflows/ci.yml)).

```bash
cargo test --workspace
./os-builder/fetch-and-build-kernel.sh   # Linux 7.3, binfmt_pe, favor_nt
./os-builder/fetch-drivers.sh            # GPU, Wi-Fi, audio drivers, firmware
./os-builder/fetch-win32-runtime.sh      # Wine, DXVK, VKD3D
./os-builder/build-all.sh                # root filesystem and ISO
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
