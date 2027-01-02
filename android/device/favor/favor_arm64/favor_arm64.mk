# FavorOS Android arm64 product (`tasks/59-android.md` §59.12).
# Native ARM64 execution with zero binary translation overhead.

$(call inherit-product, device/favor/favor_common/favor_base.mk)

PRODUCT_NAME := favor_arm64
PRODUCT_DEVICE := favor_arm64
PRODUCT_MODEL := FavorOS Android (arm64)

# Qualcomm Adreno Turnip Vulkan (with Lavapipe fallback inherited from favor_base.mk).
PRODUCT_PACKAGES += \
    vulkan.freedreno

PRODUCT_SYSTEM_DEFAULT_PROPERTIES += \
    ro.dalvik.vm.native.bridge=0

# Tablets and phones have a camera on the back; computers only one that looks at the person.
PRODUCT_COPY_FILES += \
    frameworks/native/data/etc/android.hardware.camera.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.camera.xml
