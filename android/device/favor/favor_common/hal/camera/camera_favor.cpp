// FavorOS real AIDL Camera Provider (`android.hardware.camera.provider.ICameraProvider/external/0`, `59.6`).
//
// AOSP's driver for USB cameras under the name of ours. `favor-droid` puts the cameras of the PC
// into /dev (crates/favor-droid/src/cameras.rs).

#define LOG_TAG "FavorCameraHAL"

#include <ExternalCameraProvider.h>
#include <aidl/android/hardware/camera/provider/BnCameraProvider.h>
#include <android/binder_manager.h>
#include <android/binder_process.h>
#include <log/log.h>

#include <memory>
#include <string>
#include <vector>

namespace favor::camera {

using ::aidl::android::hardware::camera::common::VendorTagSection;
using ::aidl::android::hardware::camera::device::ICameraDevice;
using ::aidl::android::hardware::camera::provider::BnCameraProvider;
using ::aidl::android::hardware::camera::provider::CameraIdAndStreamCombination;
using ::aidl::android::hardware::camera::provider::ConcurrentCameraIdCombination;
using ::aidl::android::hardware::camera::provider::ICameraProviderCallback;
using ::android::hardware::camera::provider::implementation::ExternalCameraProvider;
using ::ndk::ScopedAStatus;

class FavorCameraProvider final : public BnCameraProvider {
  public:
    FavorCameraProvider() : impl_(::ndk::SharedRefBase::make<ExternalCameraProvider>()) {}

    ScopedAStatus setCallback(const std::shared_ptr<ICameraProviderCallback>& cb) override {
        return impl_->setCallback(cb);
    }

    ScopedAStatus getVendorTags(std::vector<VendorTagSection>* out) override {
        return impl_->getVendorTags(out);
    }

    ScopedAStatus getCameraIdList(std::vector<std::string>* out) override {
        return impl_->getCameraIdList(out);
    }

    ScopedAStatus getCameraDeviceInterface(
        const std::string& cameraDeviceName, std::shared_ptr<ICameraDevice>* out) override {
        return impl_->getCameraDeviceInterface(cameraDeviceName, out);
    }

    ScopedAStatus notifyDeviceStateChange(int64_t newState) override {
        return impl_->notifyDeviceStateChange(newState);
    }

    ScopedAStatus getConcurrentCameraIds(
        std::vector<ConcurrentCameraIdCombination>* out) override {
        return impl_->getConcurrentCameraIds(out);
    }

    ScopedAStatus isConcurrentStreamCombinationSupported(
        const std::vector<CameraIdAndStreamCombination>& configs, bool* out) override {
        return impl_->isConcurrentStreamCombinationSupported(configs, out);
    }

  private:
    std::shared_ptr<ExternalCameraProvider> impl_;
};

}  // namespace favor::camera

int main() {
    ALOGI("Starting FavorOS AIDL Camera Provider (external/0)");
    ABinderProcess_setThreadPoolMaxThreadCount(6);
    ABinderProcess_startThreadPool();

    auto provider = ::ndk::SharedRefBase::make<favor::camera::FavorCameraProvider>();
    const std::string serviceName =
        std::string(favor::camera::BnCameraProvider::descriptor) + "/external/0";
    binder_status_t st = AServiceManager_addService(provider->asBinder().get(), serviceName.c_str());
    if (st != STATUS_OK) {
        ALOGE("Failed to register %s: %d", serviceName.c_str(), st);
        return 1;
    }

    ALOGI("Registered %s", serviceName.c_str());
    ABinderProcess_joinThreadPool();
    return 1;
}
