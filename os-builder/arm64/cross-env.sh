# Sourced by build-apps.sh and build-win32.sh: Rust and C cross-compilation for arm64.
# Needs BUILD_DIR and SYS (the arm64 build root).
T=aarch64-unknown-linux-gnu
L="${SYS}/usr/lib/aarch64-linux-gnu"
export PATH="${HOME}/.cargo/bin:${PATH}"
export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR="${SYS}" PKG_CONFIG_LIBDIR="${L}/pkgconfig:${SYS}/usr/share/pkgconfig"
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++
export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
export CFLAGS_aarch64_unknown_linux_gnu="--sysroot=${SYS}" CXXFLAGS_aarch64_unknown_linux_gnu="--sysroot=${SYS}"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=--sysroot=${SYS} -C link-arg=-L${L} -C link-arg=-Wl,-rpath-link,${L}"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu="--sysroot=${SYS}"
