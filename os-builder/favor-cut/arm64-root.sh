#!/usr/bin/env bash
# arm64-root.sh SYSROOT DEPS : unpacks the arm64 packages of deps.txt into the sysroot; nothing of arm64 is run.
# Then the build tools of Qt and KDE in it become links to those of this root (the same versions).
set -euo pipefail
shopt -s nullglob
R="$1" DEPS="$2"
A=(-o Dir="$R" -o Dir::Bin::methods=/usr/lib/apt/methods -o Dir::Bin::dpkg=/usr/bin/dpkg -o APT::Architecture=arm64 -o APT::Architectures::=arm64 -o Dir::State::status="$R/var/lib/dpkg/status" -o APT::Sandbox::User=root -o Dir::Etc::trusted=/etc/apt/trusted.gpg -o Dir::Etc::trustedparts=/etc/apt/trusted.gpg.d)
mkdir -p "$R/var/lib/apt/lists/partial" "$R/var/cache/apt/archives/partial"
apt-get "${A[@]}" update -q | tail -2
have=(); for p in $(cat "$DEPS"); do case $p in cmake|ninja-build|g++|git|gettext|file|patchelf|locales|g++-*|clang|lld|llvm|qemu-user|autoconf|automake|libtool) continue;; esac
  if [[ "$(apt-cache "${A[@]}" policy "$p")" =~ Candidate:\ [^\(] ]]; then have+=("$p"); else echo "no package: $p"; fi; done
apt-get "${A[@]}" install -y --no-install-recommends --download-only "${have[@]}" | tail -4
for d in "$R"/var/cache/apt/archives/*.deb; do dpkg-deb -x "$d" "$R"; done
rm -f "$R"/var/cache/apt/archives/*.deb
du -sh "$R"
n=0
link() { [ -x "$2" ] && [ ! -d "$2" ] && { ln -sfn "$2" "$1"; n=$((n+1)); }; return 0; }
for f in $R/usr/lib/qt6/bin/* $R/usr/lib/qt6/libexec/*; do link "$f" "${f#$R}"; done
for f in $R/usr/lib/aarch64-linux-gnu/libexec/kf6/* $R/usr/lib/aarch64-linux-gnu/qt6/libexec/*; do [ -e "$f" ] || continue; g="${f#$R}"; link "$f" "${g/aarch64/x86_64}"; done
for f in "$R"/usr/bin/*kf6* "$R"/usr/bin/{kconfig_compiler_kf6,desktoptojson,meinproc6,checkXML6,glslang,glslangValidator,spirv-*,protoc,qtpaths6,qmake6}; do if [ -e "$f" ] || [ -L "$f" ]; then link "$f" "${f#$R}"; fi; done
echo "$n tools"
