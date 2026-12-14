// VPR adapter to NVIDIA Audio2Face-3D-SDK (MIT), pinned upstream
// 1ca0f02535ed774f5dbcd724a31cd486368dc783.
// Uses the original SDK; no synthetic weights or alternate media transport.
#include <audio2face/audio2face.h>
#include <audio2x/cuda_utils.h>
#include <cmath>
#include <cstdint>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <vector>
#include <string>
#include <map>

namespace {
void check(std::error_code ec) {
    if (ec) throw std::runtime_error(ec.message());
}
struct Destroy {
    void operator()(nva2f::IBlendshapeExecutorBundle* p) const {
        if (p) p->Destroy();
    }
};
struct Output {
    std::size_t width;
    std::size_t frames = 0;
    bool failed = false;
};
bool collect(void* opaque, const nva2f::IBlendshapeExecutor::DeviceResults& result) {
    auto& out = *static_cast<Output*>(opaque);
    if (result.trackIndex != 0 || result.weights.Size() != out.width || out.frames >= 1500) {
        out.failed = true;
        return false;
    }
    std::vector<float> values(out.width);
    if (nva2x::CopyDeviceToHost(
            nva2x::HostTensorFloatView{values.data(), values.size()}, result.weights)) {
        out.failed = true;
        return false;
    }
    for (float value : values) {
        if (!std::isfinite(value)) {
            out.failed = true;
            return false;
        }
    }
    std::cout << result.timeStampCurrentFrame;
    for (float value : values) std::cout << ' ' << value;
    std::cout << '\n';
    ++out.frames;
    return bool(std::cout);
}
}

int main(int argc, char** argv) {
    try {
        if (argc < 2 || argc > 34) throw std::runtime_error("expected model.json and optional emotion name=value");
        std::map<std::string, float> requested;
        for (int i = 2; i < argc; ++i) {
            std::string arg(argv[i]);
            auto split = arg.find('=');
            if (split == std::string::npos || split == 0) throw std::runtime_error("invalid emotion argument");
            std::size_t used = 0;
            auto value = std::stof(arg.substr(split + 1), &used);
            if (used != arg.size() - split - 1 || !std::isfinite(value) || value < 0 || value > 1
                    || !requested.emplace(arg.substr(0, split), value).second)
                throw std::runtime_error("invalid emotion weight");
        }
        // Input is bounded raw PCM16LE mono 16kHz, not a file or network URL.
        std::vector<float> audio;
        char lo, hi;
        while (std::cin.get(lo)) {
            if (!std::cin.get(hi) || audio.size() >= 960000)
                throw std::runtime_error("invalid PCM length");
            const auto bits = static_cast<unsigned char>(lo)
                | (static_cast<unsigned int>(static_cast<unsigned char>(hi)) << 8);
            const int sample = bits >= 32768 ? static_cast<int>(bits) - 65536 : bits;
            audio.push_back(sample / 32768.0f);
        }
        if (audio.empty()) throw std::runtime_error("empty PCM");
        check(nva2x::SetCudaDeviceIfNeeded(0));
        // Read actual named emotion channels from this model, not assumed indices.
        struct ModelDestroy {
            void operator()(nva2f::IRegressionModel::IGeometryModelInfo* p) const {
                if (p) p->Destroy();
            }
        };
        std::unique_ptr<nva2f::IRegressionModel::IGeometryModelInfo, ModelDestroy> model(
            nva2f::ReadRegressionModelInfo(argv[1]));
        if (!model) throw std::runtime_error("SDK model metadata unavailable");
        std::unique_ptr<nva2f::IBlendshapeExecutorBundle, Destroy> bundle(
            nva2f::ReadRegressionBlendshapeSolveExecutorBundle(
                1, argv[1], nva2f::IGeometryExecutor::ExecutionOption::Skin,
                true, 25, 1, nullptr, nullptr));
        if (!bundle) throw std::runtime_error("SDK bundle unavailable");
        auto& executor = bundle->GetExecutor();
        Output output{executor.GetWeightCount()};
        if (output.width == 0 || output.width > 256)
            throw std::runtime_error("invalid SDK weight count");
        check(executor.SetResultsCallback(collect, &output));
        auto& emotion = bundle->GetEmotionAccumulator(0);
        auto& network = model->GetNetworkInfo();
        if (network.GetEmotionsCount() != emotion.GetEmotionSize())
            throw std::runtime_error("SDK emotion dimension mismatch");
        auto defaults = network.GetDefaultEmotion();
        if (defaults.Size() != emotion.GetEmotionSize())
            throw std::runtime_error("SDK default emotion dimension mismatch");
        std::vector<float> values(defaults.Data(), defaults.Data() + defaults.Size());
        for (std::size_t i = 0; i < values.size(); ++i) {
            auto found = requested.find(network.GetEmotionName(i));
            if (found != requested.end()) {
                values[i] = found->second;
                requested.erase(found);
            }
        }
        if (!requested.empty()) throw std::runtime_error("unsupported named emotion");
        check(emotion.Accumulate(0, nva2x::HostTensorFloatConstView{values.data(), values.size()}, bundle->GetCudaStream().Data()));
        check(emotion.Close());
        auto& accumulator = bundle->GetAudioAccumulator(0);
        check(accumulator.Accumulate(nva2x::HostTensorFloatConstView{audio.data(), audio.size()}, bundle->GetCudaStream().Data()));
        check(accumulator.Close());
        std::size_t iterations = 0;
        while (nva2x::GetNbReadyTracks(executor) > 0) {
            if (++iterations > 1600 || output.failed)
                throw std::runtime_error("SDK execution failed");
            check(executor.Execute(nullptr));
        }
        check(executor.Wait(0));
        if (output.failed || output.frames == 0 || !std::cout)
            throw std::runtime_error("SDK output unavailable");
        return 0;
    } catch (const std::exception& e) {
        std::cerr << "Audio2Face adapter: " << e.what() << '\n';
        return 1;
    }
}
