# FavorOS Android arm64 BoardConfig (`tasks/59-android.md` §59.12).

TARGET_BOARD_PLATFORM := favor_arm64
TARGET_ARCH := arm64
TARGET_ARCH_VARIANT := armv8-a
TARGET_CPU_ABI := arm64-v8a
TARGET_CPU_VARIANT := generic

TARGET_2ND_ARCH := arm
TARGET_2ND_ARCH_VARIANT := armv8-a
TARGET_2ND_CPU_ABI := armeabi-v7a
TARGET_2ND_CPU_ABI2 := armeabi
TARGET_2ND_CPU_VARIANT := generic

# Newer ARM processors do not run 32-bit programs. These two are 32-bit by default: with both
# kinds in the image, Android takes the one for `ro.zygote`, which favor-droid sets by the processor.
TARGET_DYNAMIC_64_32_MEDIASERVER := true
TARGET_DYNAMIC_64_32_DRMSERVER := true

include device/favor/favor_common/BoardConfigCommon.mk
