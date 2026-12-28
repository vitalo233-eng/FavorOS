// FavorOS real AIDL Audio HAL service (`android.hardware.audio.core.IModule/default` +
// `IConfig/default`) bridging PCM streams directly to host PipeWire via `/run/favor-host/audio.sock`
// (`tasks/59-android.md` §59.5, §59.6).
//
// Playback streams connect with `PLAY\n` -> host `pw-cat --playback`.
// Capture streams connect with `REC <package>\n` -> FavorOS microphone permission gate -> `pw-cat --record`.

#define LOG_TAG "FavorAudioHAL"

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#include <cstdlib>
#include <ctime>
#include <memory>
#include <mutex>
#include <string>
#include <utility>
#include <vector>

#include <Log.h>
#include <android-base/logging.h>
#include <android/binder_manager.h>
#include <android/binder_process.h>

#include "core-impl/AudioPolicyConfigXmlConverter.h"
#include "core-impl/ChildInterface.h"
#include "core-impl/Config.h"
#include "core-impl/Module.h"
#include "core-impl/Stream.h"

namespace favor::audio {

namespace core = ::aidl::android::hardware::audio::core;
namespace common = ::aidl::android::media::audio::common;
namespace acommon = ::aidl::android::hardware::audio::common;
using ::ndk::ScopedAStatus;

static constexpr const char* kAudioSock = "/run/favor-host/audio.sock";

static int connect_audio_socket(const char* header) {
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0) return -1;
    sockaddr_un addr{};
    addr.sun_family = AF_UNIX;
    strncpy(addr.sun_path, kAudioSock, sizeof(addr.sun_path) - 1);
    if (connect(fd, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0) {
        close(fd);
        return -1;
    }
    // What waits in the socket is heard late.
    int waiting = 8192;
    setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &waiting, sizeof(waiting));
    size_t len = strlen(header);
    if (send(fd, header, len, MSG_NOSIGNAL) != static_cast<ssize_t>(len)) {
        close(fd);
        return -1;
    }
    return fd;
}

class FavorPipeWireStream : public core::StreamCommonImpl {
  public:
    FavorPipeWireStream(core::StreamContext* context, const Metadata& metadata)
        : core::StreamCommonImpl(context, metadata),
          frame_size_bytes_(context->getFrameSize()),
          sample_rate_(context->getSampleRate()),
          is_input_(context->isInput()) {
        context->startStreamDataProcessor();
    }

    ~FavorPipeWireStream() override {
        cleanupWorker();
        close_sock();
    }

    ::android::status_t init(core::DriverCallbackInterface*) override { return ::android::OK; }
    ::android::status_t drain(core::StreamDescriptor::DrainMode) override { return ::android::OK; }
    ::android::status_t flush() override { return ::android::OK; }
    ::android::status_t pause() override { return ::android::OK; }

    ::android::status_t standby() override {
        close_sock();
        return ::android::OK;
    }

    ::android::status_t start() override {
        std::lock_guard<std::mutex> lock(sock_mu_);
        if (sock_fd_ < 0) {
            if (is_input_) {
                sock_fd_ = connect_audio_socket("REC\n");
            } else {
                sock_fd_ = connect_audio_socket("PLAY\n");
            }
        }
        return ::android::OK;
    }

    ::android::status_t transfer(
        void* buffer, size_t frameCount, size_t* actualFrameCount, int32_t* latencyMs) override {
        const size_t bytes = frameCount * frame_size_bytes_;
        *latencyMs = 80;
        if (bytes == 0 || !buffer) {
            *actualFrameCount = 0;
            return ::android::OK;
        }

        int fd = -1;
        {
            std::lock_guard<std::mutex> lock(sock_mu_);
            if (sock_fd_ < 0) {
                sock_fd_ = connect_audio_socket(is_input_ ? "REC\n" : "PLAY\n");
            }
            fd = sock_fd_;
        }

        if (fd < 0) {
            // Host PipeWire bridge unavailable or mic denied: pace silently to avoid spinning AudioFlinger.
            if (is_input_) memset(buffer, 0, bytes);
            if (sample_rate_ > 0) {
                usleep(static_cast<useconds_t>((frameCount * 1000000ULL) / sample_rate_));
            }
            *actualFrameCount = frameCount;
            return ::android::OK;
        }

        ssize_t transferred = 0;
        if (is_input_) {
            size_t got = 0;
            auto* dst = static_cast<uint8_t*>(buffer);
            while (got < bytes) {
                ssize_t r = read(fd, dst + got, bytes - got);
                if (r <= 0) {
                    close_sock();
                    memset(dst + got, 0, bytes - got);
                    break;
                }
                got += static_cast<size_t>(r);
            }
            transferred = static_cast<ssize_t>(got);
        } else {
            size_t sent = 0;
            const auto* src = static_cast<const uint8_t*>(buffer);
            while (sent < bytes) {
                ssize_t w = send(fd, src + sent, bytes - sent, MSG_NOSIGNAL);
                if (w <= 0) {
                    close_sock();
                    break;
                }
                sent += static_cast<size_t>(w);
            }
            transferred = static_cast<ssize_t>(sent);
        }

        *actualFrameCount =
            frame_size_bytes_ > 0 ? static_cast<size_t>(transferred) / frame_size_bytes_ : frameCount;
        if (*actualFrameCount == 0) *actualFrameCount = frameCount;
        return ::android::OK;
    }

    void shutdown() override { close_sock(); }

  private:
    void close_sock() {
        std::lock_guard<std::mutex> lock(sock_mu_);
        if (sock_fd_ >= 0) {
            ::close(sock_fd_);
            sock_fd_ = -1;
        }
    }

    const size_t frame_size_bytes_;
    const int32_t sample_rate_;
    const bool is_input_;
    std::mutex sock_mu_;
    int sock_fd_ = -1;
};

class FavorStreamIn final : public core::StreamIn, public FavorPipeWireStream {
  public:
    friend class ::ndk::SharedRefBase;
    FavorStreamIn(
        core::StreamContext&& context,
        const acommon::SinkMetadata& sinkMetadata,
        const std::vector<common::MicrophoneInfo>& microphones)
        : core::StreamIn(std::move(context), microphones),
          FavorPipeWireStream(&mContextInstance, sinkMetadata) {}

  private:
    void onClose(core::StreamDescriptor::State) override { defaultOnClose(); }
};

class FavorStreamOut final : public core::StreamOut, public FavorPipeWireStream {
  public:
    friend class ::ndk::SharedRefBase;
    FavorStreamOut(
        core::StreamContext&& context,
        const acommon::SourceMetadata& sourceMetadata,
        const std::optional<common::AudioOffloadInfo>& offloadInfo)
        : core::StreamOut(std::move(context), offloadInfo),
          FavorPipeWireStream(&mContextInstance, sourceMetadata) {}

  private:
    void onClose(core::StreamDescriptor::State) override { defaultOnClose(); }
};

class FavorAudioModule final : public core::Module {
  public:
    explicit FavorAudioModule(std::unique_ptr<Configuration>&& config)
        : core::Module(Type::DEFAULT, std::move(config)) {}

  protected:
    ScopedAStatus createInputStream(
        core::StreamContext&& context,
        const acommon::SinkMetadata& sinkMetadata,
        const std::vector<common::MicrophoneInfo>& microphones,
        std::shared_ptr<core::StreamIn>* result) override {
        return createStreamInstance<FavorStreamIn>(result, std::move(context), sinkMetadata, microphones);
    }

    ScopedAStatus createOutputStream(
        core::StreamContext&& context,
        const acommon::SourceMetadata& sourceMetadata,
        const std::optional<common::AudioOffloadInfo>& offloadInfo,
        std::shared_ptr<core::StreamOut>* result) override {
        return createStreamInstance<FavorStreamOut>(result, std::move(context), sourceMetadata, offloadInfo);
    }

    int32_t getNominalLatencyMs(const common::AudioPortConfig&) override { return 80; }
};

}  // namespace favor::audio

int main() {
    std::srand(std::time(nullptr));
    ABinderProcess_setThreadPoolMaxThreadCount(8);
    ABinderProcess_startThreadPool();

    LOG(INFO) << "Starting FavorOS AIDL Audio HAL -> PipeWire bridge";

    ::aidl::android::hardware::audio::core::internal::AudioPolicyConfigXmlConverter converter{
        ::android::audio_get_audio_policy_config_file()};

    auto config = ::ndk::SharedRefBase::make<::aidl::android::hardware::audio::core::Config>(converter);
    const std::string configFqn =
        std::string(::aidl::android::hardware::audio::core::Config::descriptor) + "/default";
    if (AServiceManager_addService(config->asBinder().get(), configFqn.c_str()) != STATUS_OK) {
        LOG(WARNING) << "Failed to register FavorOS Audio Config HAL: " << configFqn;
    }

    std::vector<std::shared_ptr<::aidl::android::hardware::audio::core::Module>> modules;
    auto configs = converter.releaseModuleConfigs();
    for (auto& [name, modCfg] : *configs) {
        if (name == "default" || name == "primary") {
            auto mod = ::ndk::SharedRefBase::make<favor::audio::FavorAudioModule>(std::move(modCfg));
            const std::string fqn =
                std::string(::aidl::android::hardware::audio::core::Module::descriptor) + "/default";
            if (AServiceManager_addService(mod->asBinder().get(), fqn.c_str()) == STATUS_OK) {
                LOG(INFO) << "Registered FavorOS Audio HAL: " << fqn;
                modules.push_back(std::move(mod));
            }
            break;
        }
    }

    ABinderProcess_joinThreadPool();
    return EXIT_FAILURE;
}
