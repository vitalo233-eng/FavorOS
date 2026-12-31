// AIDL Hardware Composer 3 of FavorOS (`IComposer/default`).
//
// Every display but 0, which is Android's own and not shown, is a window on the desktop. A few plain
// layers go there as they are (`Windows::show`): the desktop puts them together with everything else
// on the screen. Whatever it could not show the same way SurfaceFlinger composes into one picture.

#define LOG_TAG "FavorHWC3"

#include <aidl/android/hardware/graphics/composer3/BnComposer.h>
#include <aidl/android/hardware/graphics/composer3/BnComposerClient.h>
#include <aidl/android/hardware/graphics/composer3/IComposerCallback.h>
#include <aidlcommonsupport/NativeHandle.h>
#include <android/binder_manager.h>
#include <android/binder_process.h>
#include <cutils/sockets.h>
#include <log/log.h>
#include <string.h>
#include <time.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <vector>

#include "windows.h"

namespace favor::hwc {

namespace hwc3 = ::aidl::android::hardware::graphics::composer3;
namespace common = ::aidl::android::hardware::graphics::common;
using ::ndk::ScopedAStatus;

static constexpr int64_t kPrimary = 0;
static constexpr int32_t kDpi = 160;

static int64_t monotonic_ns() {
    struct timespec ts {};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return static_cast<int64_t>(ts.tv_sec) * 1000000000LL + ts.tv_nsec;
}

// SurfaceFlinger keeps several displays apart by their EDID.
static std::vector<uint8_t> edid(int port) {
    std::vector<uint8_t> e(128, 0);
    const uint8_t magic[8] = {0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0};
    memcpy(e.data(), magic, 8);
    // «FVR», five bits a letter.
    const uint16_t maker = ('F' - 64) << 10 | ('V' - 64) << 5 | ('R' - 64);
    e[8] = maker >> 8;
    e[9] = maker & 0xff;
    e[10] = static_cast<uint8_t>(port);
    e[12] = static_cast<uint8_t>(port);
    e[16] = 1;
    e[17] = 36;  // 2026
    e[18] = 1;
    e[19] = 4;
    e[20] = 0x80;
    // Four descriptors; the first names the display.
    for (int d = 0; d < 4; d++) e[54 + d * 18 + 3] = 0x10;
    e[54 + 3] = 0xfc;
    char name[14];
    snprintf(name, sizeof(name), "FavorOS %d\n", port);
    memset(&e[59], ' ', 13);
    memcpy(&e[59], name, strlen(name));
    uint8_t sum = 0;
    for (int i = 0; i < 127; i++) sum += e[i];
    e[127] = static_cast<uint8_t>(256 - sum);
    return e;
}

class FavorComposerClient final : public hwc3::BnComposerClient {
  public:
    explicit FavorComposerClient(std::shared_ptr<Windows> windows) : windows_(std::move(windows)) {
        vsync_thread_ = std::thread([this]() { vsync_loop(); });
    }

    ~FavorComposerClient() override {
        windows_->set_hotplug(nullptr);
        stop_vsync_.store(true);
        if (vsync_thread_.joinable()) vsync_thread_.join();
    }

    ScopedAStatus createLayer(int64_t display, int32_t, int64_t* out_layer) override {
        std::lock_guard<std::mutex> lock(mu_);
        int64_t id = next_layer_id_++;
        displays_[display].layers[id] = {};
        *out_layer = id;
        return ScopedAStatus::ok();
    }

    ScopedAStatus destroyLayer(int64_t display, int64_t layer) override {
        std::lock_guard<std::mutex> lock(mu_);
        displays_[display].layers.erase(layer);
        windows_->forget_layer(static_cast<int>(display), layer);
        return ScopedAStatus::ok();
    }

    ScopedAStatus createVirtualDisplay(
        int32_t, int32_t, common::PixelFormat, int32_t, hwc3::VirtualDisplay*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_NO_RESOURCES);
    }

    ScopedAStatus destroyVirtualDisplay(int64_t) override { return ScopedAStatus::ok(); }

    ScopedAStatus executeCommands(
        const std::vector<hwc3::DisplayCommand>& commands,
        std::vector<hwc3::CommandResultPayload>* results) override {
        using Result = hwc3::CommandResultPayload;
        std::lock_guard<std::mutex> lock(mu_);
        results->clear();
        {
            std::lock_guard<std::mutex> cb_lock(cb_mu_);
            for (int64_t d : gone_) displays_.erase(d);
            gone_.clear();
        }
        for (const auto& cmd : commands) {
            Display& d = displays_[cmd.display];
            for (const auto& lc : cmd.layers) {
                if (lc.layerLifecycleBatchCommandType ==
                    hwc3::LayerLifecycleBatchCommandType::DESTROY) {
                    d.layers.erase(lc.layer);
                    windows_->forget_layer(static_cast<int>(cmd.display), lc.layer);
                    continue;
                }
                Layer& l = d.layers[lc.layer];
                if (lc.composition) l.type = lc.composition->composition;
                if (lc.displayFrame) l.frame = *lc.displayFrame;
                if (lc.sourceCrop) l.crop = *lc.sourceCrop;
                if (lc.transform) l.transform = lc.transform->transform;
                if (lc.blendMode) l.blend = lc.blendMode->blendMode;
                if (lc.planeAlpha) l.alpha = lc.planeAlpha->alpha;
                if (lc.dataspace) l.dataspace = lc.dataspace->dataspace;
                if (lc.z) l.z = lc.z->z;
                if (lc.color) l.color = *lc.color;
                if (lc.colorTransform) l.tinted = !identity(*lc.colorTransform);
                if (lc.brightness) l.dimmed = lc.brightness->brightness < 0.999f;
                if (lc.luts) l.luts = lc.luts->pfd.get() >= 0;
                if (lc.bufferSlotsToClear) {
                    for (int slot : *lc.bufferSlotsToClear) l.slots.erase(slot);
                }
                if (lc.buffer) {
                    if (lc.buffer->handle && !lc.buffer->handle->fds.empty()) {
                        l.slots[lc.buffer->slot] = keep(*lc.buffer->handle);
                    }
                    l.slot = lc.buffer->slot;
                    l.fence.reset(lc.buffer->fence.get() >= 0 ? dup(lc.buffer->fence.get()) : -1);
                    l.fresh = true;
                }
            }
            if (cmd.colorTransformMatrix) d.tinted = !identity(*cmd.colorTransformMatrix);
            if (cmd.clientTarget) {
                const auto& b = cmd.clientTarget->buffer;
                if (b.handle && !b.handle->fds.empty()) {
                    // Kept until the picture is shown; the window layer takes it over.
                    d.handle = keep(*b.handle);
                }
                d.slot = b.slot;
                d.fence.reset(b.fence.get() >= 0 ? dup(b.fence.get()) : -1);
            }
            if (cmd.validateDisplay || cmd.presentOrValidateDisplay) {
                if (cmd.presentOrValidateDisplay) {
                    hwc3::PresentOrValidate pov{};
                    pov.display = cmd.display;
                    pov.result = hwc3::PresentOrValidate::Result::Validated;
                    results->push_back(Result::make<Result::presentOrValidateResult>(pov));
                }
                // Nobody sees display 0. Elsewhere SurfaceFlinger composes either all or nothing.
                d.direct = cmd.display == kPrimary || direct(cmd.display, d);
                hwc3::ChangedCompositionTypes changed{};
                changed.display = cmd.display;
                for (auto& [id, l] : d.layers) {
                    if (d.direct || l.type == hwc3::Composition::CLIENT) continue;
                    // SurfaceFlinger asks anew with the next picture.
                    l.type = hwc3::Composition::CLIENT;
                    hwc3::ChangedCompositionLayer cl{};
                    cl.layer = id;
                    cl.composition = hwc3::Composition::CLIENT;
                    changed.layers.push_back(cl);
                }
                if (!changed.layers.empty()) {
                    results->push_back(
                        Result::make<Result::changedCompositionTypes>(std::move(changed)));
                }
            }
            if (cmd.presentDisplay) {
                // Shown as soon as it is drawn: that moment paces the programs. Without a fence the
                // picture is ready already.
                Released free;
                if (d.direct && cmd.display != kPrimary) {
                    std::vector<Plane> planes = planes_of(d, true);
                    for (const auto& p : planes) {
                        if (p.fence < 0) continue;
                        hwc3::PresentFence shown{};
                        shown.display = cmd.display;
                        shown.fence = ndk::ScopedFileDescriptor(dup(p.fence));
                        results->push_back(Result::make<Result::presentFence>(std::move(shown)));
                        break;
                    }
                    if (!windows_->show(static_cast<int>(cmd.display), std::move(planes), &free)) {
                        refresh(cmd.display);
                    }
                } else if (d.fence.get() >= 0) {
                    hwc3::PresentFence shown{};
                    shown.display = cmd.display;
                    shown.fence = ndk::ScopedFileDescriptor(dup(d.fence.get()));
                    results->push_back(Result::make<Result::presentFence>(std::move(shown)));
                }
                if (!d.direct && cmd.display != kPrimary && d.slot >= 0) {
                    windows_->present(static_cast<int>(cmd.display), d.slot, std::move(d.handle),
                                      std::move(d.fence), filled(cmd.display, d));
                    windows_->leave_planes(static_cast<int>(cmd.display), &free);
                }
                d.handle.reset();
                d.fence.reset();
                hwc3::ReleaseFences rf{};
                rf.display = cmd.display;
                for (auto& [id, fd] : free) {
                    if (fd < 0) continue;
                    hwc3::ReleaseFences::Layer rl{};
                    rl.layer = id;
                    rl.fence = ndk::ScopedFileDescriptor(fd.release());
                    rf.layers.push_back(std::move(rl));
                }
                for (auto& [id, l] : d.layers) {
                    l.fresh = false;
                    l.fence.reset();
                }
                results->push_back(Result::make<Result::releaseFences>(std::move(rf)));
            }
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus getActiveConfig(int64_t display, int32_t* out) override {
        *out = windows_->mode(display).id;
        return ScopedAStatus::ok();
    }

    ScopedAStatus getColorModes(int64_t, std::vector<hwc3::ColorMode>* out) override {
        *out = {hwc3::ColorMode::NATIVE};
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDataspaceSaturationMatrix(common::Dataspace, std::vector<float>* out) override {
        *out = {1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1};
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayAttribute(
        int64_t display, int32_t, hwc3::DisplayAttribute attr, int32_t* out) override {
        DisplayMode m = windows_->mode(display);
        switch (attr) {
            case hwc3::DisplayAttribute::WIDTH: *out = m.width; break;
            case hwc3::DisplayAttribute::HEIGHT: *out = m.height; break;
            case hwc3::DisplayAttribute::VSYNC_PERIOD: *out = m.period_ns; break;
            case hwc3::DisplayAttribute::DPI_X:
            case hwc3::DisplayAttribute::DPI_Y: *out = kDpi * 1000; break;
            default: *out = 0; break;
        }
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayCapabilities(
        int64_t, std::vector<hwc3::DisplayCapability>* out) override {
        out->clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayConfigs(int64_t display, std::vector<int32_t>* out) override {
        *out = {windows_->mode(display).id};
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayConfigurations(
        int64_t display, int32_t, std::vector<hwc3::DisplayConfiguration>* out) override {
        DisplayMode m = windows_->mode(display);
        hwc3::DisplayConfiguration cfg{};
        cfg.configId = m.id;
        cfg.width = m.width;
        cfg.height = m.height;
        cfg.vsyncPeriod = m.period_ns;
        cfg.dpi = hwc3::DisplayConfiguration::Dpi{.x = kDpi, .y = kDpi};
        *out = {cfg};
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayConnectionType(int64_t, hwc3::DisplayConnectionType* out) override {
        *out = hwc3::DisplayConnectionType::INTERNAL;
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayIdentificationData(
        int64_t display, hwc3::DisplayIdentification* out) override {
        out->port = static_cast<int8_t>(display);
        out->data = edid(static_cast<int>(display));
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayName(int64_t display, std::string* out) override {
        *out = "FavorOS " + std::to_string(display);
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayVsyncPeriod(int64_t display, int32_t* out) override {
        *out = windows_->mode(display).period_ns;
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayedContentSample(
        int64_t, int64_t, int64_t, hwc3::DisplayContentSample*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }

    ScopedAStatus getDisplayedContentSamplingAttributes(
        int64_t, hwc3::DisplayContentSamplingAttributes*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }

    ScopedAStatus getDisplayPhysicalOrientation(int64_t, common::Transform* out) override {
        *out = common::Transform::NONE;
        return ScopedAStatus::ok();
    }

    ScopedAStatus getHdrCapabilities(int64_t, hwc3::HdrCapabilities* out) override {
        out->types.clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus getMaxVirtualDisplayCount(int32_t* out) override {
        *out = 0;
        return ScopedAStatus::ok();
    }

    ScopedAStatus getPerFrameMetadataKeys(
        int64_t, std::vector<hwc3::PerFrameMetadataKey>* out) override {
        out->clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus getReadbackBufferAttributes(int64_t, hwc3::ReadbackBufferAttributes*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }

    ScopedAStatus getReadbackBufferFence(int64_t, ::ndk::ScopedFileDescriptor*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }

    ScopedAStatus getRenderIntents(
        int64_t, hwc3::ColorMode, std::vector<hwc3::RenderIntent>* out) override {
        *out = {hwc3::RenderIntent::COLORIMETRIC};
        return ScopedAStatus::ok();
    }

    ScopedAStatus getSupportedContentTypes(int64_t, std::vector<hwc3::ContentType>* out) override {
        out->clear();
        return ScopedAStatus::ok();
    }

    ScopedAStatus getDisplayDecorationSupport(
        int64_t, std::optional<common::DisplayDecorationSupport>* out) override {
        *out = std::nullopt;
        return ScopedAStatus::ok();
    }

    ScopedAStatus registerCallback(const std::shared_ptr<hwc3::IComposerCallback>& cb) override {
        {
            std::lock_guard<std::mutex> lock(cb_mu_);
            callback_ = cb;
        }
        if (!cb) {
            windows_->set_hotplug(nullptr);
            return ScopedAStatus::ok();
        }
        cb->onHotplug(kPrimary, true);
        windows_->set_hotplug([this, cb](int port, bool connected) {
            if (!connected) {
                // `mu_` is not taken here: this comes from inside `Windows`, which it calls.
                std::lock_guard<std::mutex> lock(cb_mu_);
                vsync_.erase(port);
                gone_.insert(port);
            }
            cb->onHotplug(port, connected);
        });
        return ScopedAStatus::ok();
    }

    ScopedAStatus setActiveConfig(int64_t, int32_t) override { return ScopedAStatus::ok(); }

    ScopedAStatus setActiveConfigWithConstraints(
        int64_t, int32_t, const hwc3::VsyncPeriodChangeConstraints&,
        hwc3::VsyncPeriodChangeTimeline* out) override {
        out->newVsyncAppliedTimeNanos = monotonic_ns();
        out->refreshRequired = false;
        return ScopedAStatus::ok();
    }

    ScopedAStatus setBootDisplayConfig(int64_t, int32_t) override { return ScopedAStatus::ok(); }
    ScopedAStatus clearBootDisplayConfig(int64_t) override { return ScopedAStatus::ok(); }
    ScopedAStatus getPreferredBootDisplayConfig(int64_t display, int32_t* out) override {
        *out = windows_->mode(display).id;
        return ScopedAStatus::ok();
    }
    ScopedAStatus setAutoLowLatencyMode(int64_t, bool) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }
    ScopedAStatus setClientTargetSlotCount(int64_t, int32_t) override { return ScopedAStatus::ok(); }
    ScopedAStatus setColorMode(int64_t, hwc3::ColorMode, hwc3::RenderIntent) override {
        return ScopedAStatus::ok();
    }
    ScopedAStatus setContentType(int64_t, hwc3::ContentType) override { return ScopedAStatus::ok(); }
    ScopedAStatus setDisplayedContentSamplingEnabled(
        int64_t, bool, hwc3::FormatColorComponent, int64_t) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }
    ScopedAStatus setPowerMode(int64_t, hwc3::PowerMode) override { return ScopedAStatus::ok(); }
    ScopedAStatus setReadbackBuffer(
        int64_t, const ::aidl::android::hardware::common::NativeHandle&,
        const ::ndk::ScopedFileDescriptor&) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }
    ScopedAStatus setVsyncEnabled(int64_t display, bool enabled) override {
        std::lock_guard<std::mutex> lock(cb_mu_);
        if (enabled) {
            vsync_.insert(display);
        } else {
            vsync_.erase(display);
        }
        vsync_cv_.notify_all();
        return ScopedAStatus::ok();
    }
    ScopedAStatus setIdleTimerEnabled(int64_t, int32_t) override { return ScopedAStatus::ok(); }
    ScopedAStatus getOverlaySupport(hwc3::OverlayProperties*) override {
        return ScopedAStatus::ok();
    }
    ScopedAStatus getHdrConversionCapabilities(
        std::vector<common::HdrConversionCapability>* out) override {
        out->clear();
        return ScopedAStatus::ok();
    }
    ScopedAStatus setHdrConversionStrategy(
        const common::HdrConversionStrategy&, common::Hdr* out) override {
        *out = common::Hdr::INVALID;
        return ScopedAStatus::ok();
    }
    ScopedAStatus setRefreshRateChangedCallbackDebugEnabled(int64_t, bool) override {
        return ScopedAStatus::ok();
    }
    ScopedAStatus notifyExpectedPresent(
        int64_t, const hwc3::ClockMonotonicTimestamp&, int32_t) override {
        return ScopedAStatus::ok();
    }
    ScopedAStatus getMaxLayerPictureProfiles(int64_t, int32_t* out) override {
        *out = 0;
        return ScopedAStatus::ok();
    }
    ScopedAStatus startHdcpNegotiation(
        int64_t, const ::aidl::android::hardware::drm::HdcpLevels&) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }
    ScopedAStatus getLuts(
        int64_t, const std::vector<hwc3::Buffer>&, std::vector<hwc3::Luts>* out) override {
        out->clear();
        return ScopedAStatus::ok();
    }
    ScopedAStatus getDisplayKnownVsyncSample(int64_t, hwc3::VsyncSample*) override {
        return ScopedAStatus::fromServiceSpecificError(hwc3::IComposerClient::EX_UNSUPPORTED);
    }

  private:
    struct Layer {
        hwc3::Composition type = hwc3::Composition::DEVICE;
        common::Rect frame;
        common::FRect crop;
        common::Transform transform = common::Transform::NONE;
        common::BlendMode blend = common::BlendMode::NONE;
        common::Dataspace dataspace = common::Dataspace::UNKNOWN;
        hwc3::Color color;
        float alpha = 1;
        int z = 0;
        bool tinted = false, dimmed = false, luts = false;
        std::map<int, std::shared_ptr<native_handle_t>> slots;
        int slot = -1;
        ::android::base::unique_fd fence;
        bool fresh = false;  // a picture came with this command
    };

    struct Display {
        std::map<int64_t, Layer> layers;
        std::shared_ptr<native_handle_t> handle;
        ::android::base::unique_fd fence;
        int slot = -1;
        bool tinted = false;
        bool direct = false;  // its layers go to the window as they are
    };

    static bool identity(const std::vector<float>& m) {
        for (size_t i = 0; i < m.size(); i++) {
            if (std::abs(m[i] - (i % 5 == 0 ? 1.f : 0.f)) > 0.001f) return false;
        }
        return true;
    }

    static std::shared_ptr<native_handle_t> keep(
        const ::aidl::android::hardware::common::NativeHandle& handle) {
        return {::android::dupFromAidl(handle), [](native_handle_t* h) {
                    native_handle_close(h);
                    native_handle_delete(h);
                }};
    }

    static bool nothing(const Layer& l) {
        // Black under everything is what the window has anyway.
        return l.type == hwc3::Composition::SOLID_COLOR && l.color.r == 0 && l.color.g == 0 &&
               l.color.b == 0;
    }

    // Lowest first. `take`: with their fences.
    static std::vector<Plane> planes_of(Display& d, bool take) {
        std::vector<std::pair<int64_t, Layer*>> order;
        for (auto& [id, l] : d.layers) {
            if (!nothing(l)) order.emplace_back(id, &l);
        }
        std::stable_sort(order.begin(), order.end(),
                         [](const auto& a, const auto& b) { return a.second->z < b.second->z; });
        std::vector<Plane> planes;
        for (auto& [id, l] : order) {
            Plane p;
            p.layer = id;
            p.slot = l->slot;
            auto h = l->slots.find(l->slot);
            if (h != l->slots.end()) p.handle = h->second;
            if (take) p.fence = std::move(l->fence);
            p.fresh = l->fresh;
            p.opaque = l->blend == common::BlendMode::NONE;
            p.crop[0] = l->crop.left, p.crop[1] = l->crop.top;
            p.crop[2] = l->crop.right, p.crop[3] = l->crop.bottom;
            p.frame[0] = l->frame.left, p.frame[1] = l->frame.top;
            p.frame[2] = l->frame.right, p.frame[3] = l->frame.bottom;
            planes.push_back(std::move(p));
        }
        return planes;
    }

    bool direct(int64_t display, Display& d) {
        if (d.tinted) return false;
        int lowest = INT32_MAX;
        for (const auto& [id, l] : d.layers) {
            if (!nothing(l)) lowest = std::min(lowest, l.z);
        }
        for (const auto& [id, l] : d.layers) {
            if (nothing(l)) {
                if (l.z > lowest && l.color.a * l.alpha > 0) return false;
                continue;
            }
            if (l.type != hwc3::Composition::DEVICE || l.transform != common::Transform::NONE ||
                l.alpha < 0.999f || l.tinted || l.dimmed || l.luts ||
                (l.blend != common::BlendMode::NONE &&
                 l.blend != common::BlendMode::PREMULTIPLIED) ||
                (l.dataspace != common::Dataspace::UNKNOWN &&
                 l.dataspace != common::Dataspace::SRGB)) {
                return false;
            }
        }
        return windows_->can_show(static_cast<int>(display), planes_of(d, false));
    }

    void refresh(int64_t display) {
        std::shared_ptr<hwc3::IComposerCallback> cb;
        {
            std::lock_guard<std::mutex> lock(cb_mu_);
            cb = callback_;
        }
        if (cb) cb->onRefresh(display);
    }

    // Plain colours fill the display whatever the program behind them does.
    bool filled(int64_t display, const Display& d) {
        DisplayMode m = windows_->mode(static_cast<int>(display));
        for (const auto& [id, l] : d.layers) {
            if (l.type != hwc3::Composition::SOLID_COLOR && l.frame.left <= 0 && l.frame.top <= 0 &&
                l.frame.right >= m.width && l.frame.bottom >= m.height) {
                return true;
            }
        }
        return false;
    }

    void vsync_loop() {
        std::unique_lock<std::mutex> lock(cb_mu_);
        int64_t next = monotonic_ns();
        while (!stop_vsync_.load()) {
            if (vsync_.empty() || !callback_) {
                // Asleep while nothing moves.
                vsync_cv_.wait_for(lock, std::chrono::seconds(1));
                next = std::max(next, monotonic_ns());
                continue;
            }
            auto cb = callback_;
            auto displays = vsync_;
            lock.unlock();
            int32_t period = windows_->mode(kPrimary).period_ns;
            int64_t now = monotonic_ns();
            // The same beat all the time, whether somebody listens or not.
            if (next <= now) next += ((now - next) / period + 1) * period;
            timespec at{.tv_sec = next / 1000000000LL, .tv_nsec = next % 1000000000LL};
            clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &at, nullptr);
            for (int64_t d : displays) cb->onVsync(d, next, period);
            lock.lock();
        }
    }

    std::shared_ptr<Windows> windows_;
    std::mutex mu_;
    std::map<int64_t, Display> displays_;
    int64_t next_layer_id_ = 1;
    std::mutex cb_mu_;
    std::condition_variable vsync_cv_;
    std::shared_ptr<hwc3::IComposerCallback> callback_;
    std::set<int64_t> vsync_;
    std::set<int64_t> gone_;  // displays that went away, to be forgotten
    std::atomic<bool> stop_vsync_{false};
    std::thread vsync_thread_;
};

class FavorComposer final : public hwc3::BnComposer {
  public:
    explicit FavorComposer(std::shared_ptr<Windows> windows) : windows_(std::move(windows)) {}

    ScopedAStatus createClient(std::shared_ptr<hwc3::IComposerClient>* out_client) override {
        *out_client = ::ndk::SharedRefBase::make<FavorComposerClient>(windows_);
        return ScopedAStatus::ok();
    }

    ScopedAStatus getCapabilities(std::vector<hwc3::Capability>* out_caps) override {
        out_caps->clear();
        return ScopedAStatus::ok();
    }

  private:
    std::shared_ptr<Windows> windows_;
};

}  // namespace favor::hwc

int main() {
    const char* desktop = getenv("WAYLAND_DISPLAY");
    if (!desktop || !desktop[0]) desktop = "/run/favor-host/wayland-0";
    auto windows = std::make_shared<favor::hwc::Windows>();
    windows->start(desktop, android_get_control_socket("favor_windows"));

    ABinderProcess_setThreadPoolMaxThreadCount(4);
    ABinderProcess_startThreadPool();
    auto composer = ::ndk::SharedRefBase::make<favor::hwc::FavorComposer>(windows);
    const std::string name = std::string(favor::hwc::hwc3::IComposer::descriptor) + "/default";
    if (AServiceManager_addService(composer->asBinder().get(), name.c_str()) != STATUS_OK) {
        ALOGE("cannot register %s", name.c_str());
        return 1;
    }
    ABinderProcess_joinThreadPool();
    return 0;
}
