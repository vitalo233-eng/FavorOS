# FavorOS Android x86_64 BoardConfig (`tasks/59-android.md` §59.2, §59.10).

TARGET_BOARD_PLATFORM := favor_x86_64
TARGET_ARCH := x86_64
TARGET_ARCH_VARIANT := x86_64
TARGET_CPU_ABI := x86_64

TARGET_2ND_ARCH := x86
TARGET_2ND_ARCH_VARIANT := x86_64
TARGET_2ND_CPU_ABI := x86

# ARM programs run through Digitalis (Apache-2.0), an ARM64 guest for AOSP's Berberis. 64-bit only.
TARGET_NATIVE_BRIDGE_ARCH := arm64
TARGET_NATIVE_BRIDGE_ARCH_VARIANT := armv8-a
TARGET_NATIVE_BRIDGE_CPU_VARIANT := generic
TARGET_NATIVE_BRIDGE_ABI := arm64-v8a

include device/favor/favor_common/BoardConfigCommon.mk
