# FavorOS Android x86_64 product (`tasks/59-android.md` §59.2, §59.10).

$(call inherit-product, device/favor/favor_common/favor_base.mk)

PRODUCT_NAME := favor_x86_64
PRODUCT_DEVICE := favor_x86_64
PRODUCT_MODEL := FavorOS Android (x86_64)

# Vulkan drivers of the video cards, built by `os-builder/build-android-mesa.sh`. Buffers come from the
# system heap (`android/patches/05-external-minigbm.patch`), so any card can show what another one drew.
ifneq (,$(wildcard vendor/favor/mesa/x86_64))
PRODUCT_PACKAGES += \
    vulkan.intel \
    vulkan.intel_hasvk \
    vulkan.radeon \
    vulkan.virtio
endif

# The translator of ARM programs is a part of the image (`os-builder/build-android.sh` fetches it).
$(call inherit-product, frameworks/libs/binary_translation/enable_arm64_to_x86_64.mk)

# A program that has both 32-bit x86 and ARM parts runs without translation: init would put x86 last.
PRODUCT_VENDOR_PROPERTIES += \
    ro.product.cpu.abilist=x86_64,x86,arm64-v8a \
    ro.product.cpu.abilist64=x86_64,arm64-v8a \
    ro.product.cpu.abilist32=x86
