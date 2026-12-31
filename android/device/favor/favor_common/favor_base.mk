# FavorOS common Android device configuration (`tasks/59-android.md`, `docs/ANDROID-PLAN.md`).
# Shared by `favor_x86_64` and `favor_arm64`.

# Base Android 17 system, system_ext, product, and vendor foundations.
$(call inherit-product, $(SRC_TARGET_DIR)/product/core_64_bit.mk)
$(call inherit-product, $(SRC_TARGET_DIR)/product/generic_system.mk)
$(call inherit-product, $(SRC_TARGET_DIR)/product/handheld_system_ext.mk)
$(call inherit-product, $(SRC_TARGET_DIR)/product/aosp_product.mk)
$(call inherit-product, $(SRC_TARGET_DIR)/product/handheld_vendor.mk)
$(call inherit-product, $(SRC_TARGET_DIR)/product/window_extensions.mk)
# Memory limits of programs: without them every one, the system process too, gets 16 MB.
$(call inherit-product, frameworks/native/build/phone-xhdpi-6144-dalvik-heap.mk)

DISABLE_ARTIFACT_PATH_REQUIREMENTS := true
PRODUCT_ENFORCE_ARTIFACT_PATH_REQUIREMENTS := false
PRODUCT_IGNORE_ALL_ANDROIDMK := true
PRODUCT_NO_BIONIC_PAGE_SIZE_MACRO := true
PRODUCT_ENABLE_UFFD_GC := true

PRODUCT_BRAND := FavorOS
PRODUCT_MANUFACTURER := FavorOS

# FavorOS custom AIDL HALs and container integration apps.
# FavorHomeStub overrides Launcher3 / SystemUI / telephony apps via Android.bp `overrides:`.
PRODUCT_PACKAGES += \
    FavorHomeStub \
    FavorBridge \
    favor_hwcomposer_wayland \
    favor_audio_service \
    android.hardware.audio.effect.service-aidl.example \
    libbundleaidl \
    libdownmixaidl \
    libdynamicsprocessingaidl \
    libloudnessenhanceraidl \
    libpreprocessingaidl \
    libreverbaidl \
    libvisualizeraidl \
    favor_camera_provider \
    android.hardware.security.keymint-service \
    android.hardware.gatekeeper-service.nonsecure \
    android.hardware.health-service.example \
    android.hardware.power-service.example \
    android.hardware.lights-service.example

# Sounds of alarms, calls, notifications, keys and the camera's shutter.
$(call inherit-product, frameworks/base/data/sounds/AudioPackage14.mk)
PRODUCT_PRODUCT_PROPERTIES += \
    ro.config.ringtone=Atria.ogg \
    ro.config.notification_sound=Ariel.ogg \
    ro.config.alarm_alert=Argon.ogg

# Swap here is a disk, not compressed memory: its free space is what it says. Otherwise the open
# program is ended while tens of gigabytes of swap are free.
PRODUCT_VENDOR_PROPERTIES += \
    ro.lmk.swap_compression_ratio=0

# Sound and video codecs: AOSP's own service, which nobody looks for without the first property.
PRODUCT_VENDOR_PROPERTIES += \
    media.c2.hal.selection=aidl \
    debug.c2.use_dmabufheaps=1 \
    debug.stagefright.c2inputsurface=-1

# And the video hardware of the PC, where the kernel offers it as a stateful V4L2 codec.
PRODUCT_SOONG_NAMESPACES += external/v4l2_codec2
PRODUCT_PACKAGES += \
    android.hardware.media.c2-service-v4l2-favor \
    libc2plugin_store
PRODUCT_COPY_FILES += \
    device/favor/favor_common/media_codecs_c2.xml:$(TARGET_COPY_OUT_VENDOR)/etc/media_codecs_c2.xml

# A layer goes to the desktop only when it is drawn (hal/hwcomposer, Windows::show).
PRODUCT_VENDOR_PROPERTIES += \
    debug.sf.auto_latch_unsignaled=false

# Graphics stack: ANGLE (OpenGL ES over Vulkan) + Mesa Lavapipe Vulkan fallback + minigbm.
PRODUCT_PACKAGES += \
    libEGL_angle \
    libGLESv1_CM_angle \
    libGLESv2_angle \
    vulkan.lvp \
    gralloc.minigbm \
    android.hardware.graphics.allocator-service.minigbm \
    mapper.minigbm

# Pre-optimize system DEX bytecode at build time to minimize cold boot latency (`ANDROID-PLAN.md` §2).
WITH_DEXPREOPT := true
DONT_DEXPREOPT_PREBUILTS := false
PRODUCT_DEX_PREOPT_DEFAULT_COMPILER_FILTER := speed-profile
PRODUCT_ART_TARGET_INCLUDE_DEBUG_BUILD := false
USE_DEX2OAT_DEBUG := false

# Container init script, permissions, audio policy, and framework overlay.
PRODUCT_COPY_FILES += \
    device/favor/favor_common/init.favor.rc:$(TARGET_COPY_OUT_VENDOR)/etc/init/init.favor.rc \
    device/favor/favor_common/cgroups.json:$(TARGET_COPY_OUT_VENDOR)/etc/cgroups.json \
    device/favor/favor_common/audio_policy_configuration.xml:$(TARGET_COPY_OUT_VENDOR)/etc/audio_policy_configuration.xml \
    frameworks/native/data/etc/android.hardware.camera.external.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.camera.external.xml \
    frameworks/native/data/etc/android.hardware.camera.front.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.camera.front.xml \
    device/favor/favor_common/external_camera_config.xml:$(TARGET_COPY_OUT_VENDOR)/etc/external_camera_config.xml \
    device/favor/favor_common/media_profiles_V1_0.xml:$(TARGET_COPY_OUT_VENDOR)/etc/media_profiles_V1_0.xml \
    device/favor/favor_common/audio_effects_config.xml:$(TARGET_COPY_OUT_VENDOR)/etc/audio_effects_config.xml \
    device/favor/favor_common/privapp-permissions-favor.xml:$(TARGET_COPY_OUT_SYSTEM)/etc/permissions/privapp-permissions-favor.xml \
    frameworks/native/data/etc/android.software.activities_on_secondary_displays.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.software.activities_on_secondary_displays.xml \
    frameworks/native/data/etc/android.hardware.wifi.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.wifi.xml \
    frameworks/native/data/etc/android.hardware.touchscreen.multitouch.jazzhand.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.touchscreen.multitouch.jazzhand.xml \
    frameworks/native/data/etc/android.hardware.location.gps.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.location.gps.xml \
    frameworks/native/data/etc/android.hardware.gamepad.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.gamepad.xml \
    frameworks/native/data/etc/android.hardware.ethernet.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.ethernet.xml \
    frameworks/native/data/etc/android.hardware.vulkan.level-1.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.vulkan.level-1.xml \
    frameworks/native/data/etc/android.hardware.vulkan.version-1_3.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.vulkan.version-1_3.xml \
    frameworks/native/data/etc/android.hardware.vulkan.compute-0.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/android.hardware.vulkan.compute-0.xml \
    frameworks/native/data/etc/handheld_core_hardware.xml:$(TARGET_COPY_OUT_VENDOR)/etc/permissions/handheld_core_hardware.xml

DEVICE_PACKAGE_OVERLAYS += device/favor/favor_common/overlay

# `enable_uffd_gc` repeats PRODUCT_ENABLE_UFFD_GC: that one lands in the product properties, which the
# step that precompiles programs does not read here, and Android then throws the compiled code away.
# System & vendor properties: no lockscreen, container HAL binding.
PRODUCT_SYSTEM_DEFAULT_PROPERTIES += \
    ro.favor.os=1 \
    ro.dalvik.vm.enable_uffd_gc=true \
    sys.use_memfd=true \
    ro.hardware.egl=angle \
    ro.hardware.vulkan=lvp \
    ro.hardware.hwcomposer=favor \
    ro.hardware.gralloc=minigbm \
    ro.hardware.audio.primary=favor \
    ro.hardware.camera=favor \
    ro.config.low_ram=false \
    ro.telephony.disable-call=true \
    ro.favor.bluetooth=absent \
    ro.setupwizard.mode=DISABLED \
    ro.adb.secure=1 \
    persist.sys.usb.config=none

# Optional Google Services (GApps default) or microG slot (`59.9`, `ANDROID-PLAN.md` §6).
FAVOR_GAPPS_VARIANT ?= none
ifeq ($(FAVOR_GAPPS_VARIANT),gapps)
    $(call inherit-product-if-exists, vendor/favor/gapps/gapps.mk)
else ifeq ($(FAVOR_GAPPS_VARIANT),microg)
    $(call inherit-product-if-exists, vendor/favor/microg/microg.mk)
endif

# System programs are signed with our own keys: with the public AOSP test keys any stranger's APK could claim system rights.
ifneq (,$(wildcard vendor/favor/keys/releasekey.x509.pem))
PRODUCT_DEFAULT_DEV_CERTIFICATE := vendor/favor/keys/releasekey
endif
