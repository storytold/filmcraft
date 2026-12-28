// The C ABI implementation over ins::VideoStitcher. See insta360_shim.h for
// the contract this file keeps.

#include "insta360_shim.h"

#include <atomic>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "stitcher/ins_common.h"
#include "stitcher/ins_stitcher.h"

namespace {

// One bake job. The SDK's callbacks fire on its worker threads and only ever
// touch this state through the mutex; `finish` is first-wins so a late
// callback cannot overwrite a cancellation or a second terminal report.
struct Job {
    std::unique_ptr<ins::VideoStitcher> stitcher;
    std::mutex mutex;
    std::condition_variable cv;
    std::atomic<int> progress{0};
    // Read without the lock by MsStitchJobDone (a poll from another thread).
    std::atomic<bool> done{false};
    std::atomic<bool> cancelled{false};
    bool started = false;
    int result = 0; // 0 when it succeeded; the SDK's error code otherwise.
    std::string error_info;

    void finish(int code) {
        {
            std::lock_guard<std::mutex> lock(mutex);
            if (done || cancelled) {
                return;
            }
            result = code;
            done = true;
        }
        cv.notify_all();
    }
};

std::vector<std::string> to_paths(const char* const* inputs, int count) {
    std::vector<std::string> paths;
    paths.reserve(static_cast<size_t>(count));
    for (int i = 0; i < count; ++i) {
        paths.emplace_back(inputs[i] ? inputs[i] : "");
    }
    return paths;
}

} // namespace

int MsInit(const char* model_root_dir, const char* log_path, int log_level) {
    static std::once_flag once;
    int rc = 0;
    std::call_once(once, [&]() {
        try {
            ins::InitEnv();
            if (log_path != nullptr && *log_path != '\0') {
                ins::SetLogPath(log_path);
            }
            ins::SetLogLevel(static_cast<ins::InsLogLevel>(log_level));
            if (model_root_dir != nullptr && *model_root_dir != '\0') {
                ins::SetModelFileRootDir(model_root_dir);
            }
        } catch (...) {
            rc = 1;
        }
    });
    return rc;
}

const char* MsVersion() {
    static const std::string version = ins::GetVersion();
    return version.c_str();
}

int MsGetMediaFileInfo(const char* const* inputs, int input_count, MsMediaInfo* out) {
    if (inputs == nullptr || input_count < 1 || input_count > 2 || out == nullptr) {
        return 1;
    }
    try {
        ins::MediaFileInfo info;
        if (!ins::GetMediaFileInfo(to_paths(inputs, input_count), info)) {
            return 2;
        }
        out->media_type = static_cast<int>(info.media_type);
        out->width = info.width;
        out->height = info.height;
        out->fps = info.fps;
        out->bitrate = info.bitrate;
        out->duration_ms = info.duration_ms;
        return 0;
    } catch (...) {
        return 3;
    }
}

void* MsStitchJobNew(const MsStitchParams* params) {
    if (params == nullptr || params->inputs == nullptr || params->output == nullptr ||
        params->input_count < 1 || params->input_count > 2) {
        return nullptr;
    }
    std::unique_ptr<Job> job = std::make_unique<Job>();
    job->stitcher = std::make_unique<ins::VideoStitcher>();
    try {
        ins::VideoStitcher& s = *job->stitcher;
        s.SetInputPath(to_paths(params->inputs, params->input_count));
        s.SetOutputPath(params->output);
        s.SetStitchType(static_cast<ins::STITCH_TYPE>(params->stitch_type));
        if (params->output_width != MS_DEFAULT_INT32 && params->output_height != MS_DEFAULT_INT32) {
            s.SetOutputSize(params->output_width, params->output_height);
        }
        if (params->bitrate != MS_DEFAULT_INT64) {
            s.SetOutputBitRate(params->bitrate);
        }
        // DirectionLock depends on FlowState: the SDK requires FlowState on.
        const bool flow = params->flowstate != 0 || params->direction_lock != 0;
        s.EnableFlowState(flow);
        s.EnableDirectionLock(params->direction_lock != 0);
        s.EnableDenoise(params->denoise != 0);
        s.EnableStitchFusion(params->stitch_fusion != 0);
        s.EnableCuda(params->cuda != 0);
        s.EnableH265Encoder(params->h265 != 0);
        s.Enable10BitExport(params->ten_bit != 0);
        // The Color suite: every unset slider keeps the SDK's neutral default.
        if (params->color_exposure != MS_DEFAULT_INT32) s.SetExposure(params->color_exposure);
        if (params->color_highlights != MS_DEFAULT_INT32) s.SetHighlights(params->color_highlights);
        if (params->color_shadows != MS_DEFAULT_INT32) s.SetShadows(params->color_shadows);
        if (params->color_contrast != MS_DEFAULT_INT32) s.SetContrast(params->color_contrast);
        if (params->color_brightness != MS_DEFAULT_INT32) s.SetBrightness(params->color_brightness);
        if (params->color_blackpoint != MS_DEFAULT_INT32) s.SetBlackpoint(params->color_blackpoint);
        if (params->color_saturation != MS_DEFAULT_INT32) s.SetSaturation(params->color_saturation);
        if (params->color_vibrance != MS_DEFAULT_INT32) s.SetVibrance(params->color_vibrance);
        if (params->color_warmth != MS_DEFAULT_INT32) s.SetWarmth(params->color_warmth);
        if (params->color_tint != MS_DEFAULT_INT32) s.SetTint(params->color_tint);
        if (params->color_definition != MS_DEFAULT_INT32) s.SetDefinition(params->color_definition);
        if (params->color_plus != MS_DEFAULT_INT32) {
            s.EnableColorPlus(params->color_plus != 0, params->color_plus_strength);
        }
        s.EnableDeflicker(params->deflicker != 0);
        s.EnableDefringe(params->defringe != 0);
        s.SetCameraAccessoryType(static_cast<ins::CameraAccessoryType>(params->accessory));
    } catch (...) {
        return nullptr;
    }
    return job.release();
}

int MsStitchJobStart(void* job_ptr) {
    Job* job = static_cast<Job*>(job_ptr);
    if (job == nullptr || job->started) {
        return 1;
    }
    job->started = true;
    job->stitcher->SetStitchProgressCallback([job](int process, int error) {
        job->progress.store(process);
        if (error != 0) {
            job->finish(error);
        } else if (process >= 100) {
            job->finish(0);
        }
    });
    job->stitcher->SetStitchStateCallback([job](int error, const char* errinfo) {
        {
            std::lock_guard<std::mutex> lock(job->mutex);
            job->error_info.assign(errinfo != nullptr ? errinfo : "");
        }
        job->finish(error);
    });
    try {
        // Asynchronous: the callbacks above carry the outcome.
        job->stitcher->StartStitch();
        return 0;
    } catch (...) {
        return 2;
    }
}

int MsStitchJobWait(void* job_ptr) {
    Job* job = static_cast<Job*>(job_ptr);
    if (job == nullptr) {
        return 1;
    }
    std::unique_lock<std::mutex> lock(job->mutex);
    job->cv.wait(lock, [job] { return job->done || job->cancelled; });
    if (job->cancelled) {
        return -2;
    }
    return job->result;
}

int MsStitchJobProgress(const void* job_ptr) {
    const Job* job = static_cast<const Job*>(job_ptr);
    return job == nullptr ? 0 : job->progress.load();
}

int MsStitchJobDone(const void* job_ptr) {
    const Job* job = static_cast<const Job*>(job_ptr);
    return job != nullptr && job->done ? 1 : 0;
}

const char* MsStitchJobError(const void* job_ptr) {
    const Job* job = static_cast<const Job*>(job_ptr);
    if (job == nullptr || job->error_info.empty()) {
        return nullptr;
    }
    return job->error_info.c_str();
}

void MsStitchJobCancel(void* job_ptr) {
    Job* job = static_cast<Job*>(job_ptr);
    if (job == nullptr) {
        return;
    }
    job->stitcher->CancelStitch();
    {
        std::lock_guard<std::mutex> lock(job->mutex);
        if (!job->done) {
            job->cancelled = true;
            job->done = true;
        }
    }
    job->cv.notify_all();
}

void MsStitchJobFree(void* job_ptr) {
    delete static_cast<Job*>(job_ptr);
}