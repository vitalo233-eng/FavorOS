# FavorOS common Android BoardConfig (`tasks/59-android.md` §59.2).
# Keeps system.img and vendor.img as UNCOMPRESSED ext4 images so FastCDC delta updates stay tiny.

include build/make/target/board/BoardConfigGsiCommon.mk

TARGET_NO_BOOTLOADER := true
TARGET_NO_KERNEL := true
TARGET_NO_RECOVERY := true
TARGET_NO_RADIOIMAGE := true

# Uncompressed, non-sparse ext4 images for optimal FastCDC chunk deduplication (`ANDROID-PLAN.md` §4).
BOARD_SYSTEMIMAGE_FILE_SYSTEM_TYPE := ext4
BOARD_VENDORIMAGE_FILE_SYSTEM_TYPE := ext4
TARGET_USERIMAGES_USE_EXT4 := true
TARGET_USERIMAGES_SPARSE_EXT_DISABLED := true
BOARD_AVB_ENABLE := false
BOARD_USES_SYSTEM_DLKMIMAGE := false

# Fold product and system_ext into system.img so favor-droid only mounts system.img + vendor.img.
TARGET_COPY_OUT_PRODUCT := system/product
TARGET_COPY_OUT_SYSTEM_EXT := system/system_ext
BOARD_PRODUCTIMAGE_FILE_SYSTEM_TYPE :=
BOARD_SYSTEM_EXTIMAGE_FILE_SYSTEM_TYPE :=

# Dynamic ext4 sizing with small headroom (set by BoardConfigGsiCommon.mk for system.img)
# keeps system.img & vendor.img compact without wasting space.
BOARD_SYSTEMIMAGE_PARTITION_RESERVED_SIZE := 67108864
BOARD_VENDORIMAGE_PARTITION_SIZE := 805306368
BOARD_USES_VENDORIMAGE := true
TARGET_COPY_OUT_VENDOR := vendor
BOARD_USES_METADATA_PARTITION := false
BOARD_EXT4_SHARE_DUP_BLOCKS := false

# Container runs with host kernel binderfs and SELinux permissive.
DEVICE_MANIFEST_FILE := device/favor/favor_common/manifest.xml
BOARD_VENDOR_SEPOLICY_DIRS += \
    device/favor/favor_common/sepolicy \
    external/minigbm/cros_gralloc/sepolicy
BOARD_KERNEL_CMDLINE += androidboot.selinux=permissive androidboot.hardware=favor

# Graphics: ANGLE (GLES over Vulkan) + Mesa Lavapipe / HW Vulkan + minigbm + Wayland hwcomposer.
TARGET_VULKAN_SUPPORT := true
TARGET_USES_HWC2 := true
NUM_FRAMEBUFFER_SURFACE_BUFFERS := 3
