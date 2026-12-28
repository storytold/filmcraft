#pragma once

// C ABI over the Insta360 MediaSDK's ins::VideoStitcher. Rust never sees the
// SDK's C++ types; every call crosses this header as plain C.
//
// Threading contract: one job is driven by one thread at a time (start, poll
// progress, wait) while any thread may cancel it. The SDK fires its callbacks
// on its own worker threads; the shim marshals them into the job's state.

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Field sentinels: a parameter set to its sentinel keeps the SDK's default.
#define MS_DEFAULT_INT32 (-2147483647 - 1)
#define MS_DEFAULT_INT64 (-9223372036854775807 - 1)

/// One bake request: the inputs, the output, and the picture parameters.
/// All strings are UTF-8 and owned by the caller until MsStitchJobNew.
typedef struct MsStitchParams {
    const char* const* inputs; ///< 1 or 2 input paths (a split-file pair passes both).
    int input_count;
    const char* output;       ///< The mp4 to write, filename included.
    int stitch_type;          ///< ins::STITCH_TYPE: 0 template, 1 optflow, 2 dynamic, 3 ai.
    int output_width;         ///< MS_DEFAULT_INT32: the SDK default (source size).
    int output_height;
    int64_t bitrate;          ///< MS_DEFAULT_INT64: match the input.
    int flowstate;            ///< != 0: FlowState gyro stabilization.
    int direction_lock;       ///< != 0: DirectionLock (implies flowstate).
    int denoise;
    int cuda;                 ///< != 0: CUDA acceleration (required by the GPU SDK).
    int h265;                 ///< != 0: H.265 encoder instead of H.264.
    int ten_bit;              ///< != 0: 10-bit export (downgraded for 8-bit sources).
    int stitch_fusion;        ///< != 0: ImageFusion (not with the template stitch).
    // The studio's Color suite: MS_DEFAULT_INT32 keeps the SDK default (0, neutral);
    // the setter is skipped for every unset slider. Definition takes [0, 100].
    int color_exposure;       ///< [-100, 100].
    int color_highlights;
    int color_shadows;
    int color_contrast;
    int color_brightness;
    int color_blackpoint;
    int color_saturation;
    int color_vibrance;
    int color_warmth;
    int color_tint;
    int color_definition;
    int color_plus;           ///< MS_DEFAULT_INT32: never requested; else != 0: on.
    float color_plus_strength; ///< ColorPlus strength; read only when color_plus is set.
    int deflicker;            ///< != 0: EnableDeflicker (the inter-lens exposure flicker).
    int defringe;             ///< != 0: EnableDefringe (the seam's colour fringe).
    int accessory;            ///< A CameraAccessoryType value (-1 auto-detect .. 100 undetermined).
} MsStitchParams;

/// Media file properties, mirroring ins::MediaFileInfo.
typedef struct MsMediaInfo {
    int media_type;   ///< An ins::MediaFileType value (the capture mode).
    int width;
    int height;
    double fps;
    int64_t bitrate;  ///< Bits per second.
    int64_t duration_ms;
} MsMediaInfo;

/// Initialise the SDK once per process: InitEnv, then the log and model-root
/// settings. `model_root_dir` or `log_path` may be NULL. `log_level` is an
/// ins::InsLogLevel (0 verbose .. 4 fatal). Returns 0 on success.
int MsInit(const char* model_root_dir, const char* log_path, int log_level);

/// The SDK version, e.g. "3.2.0". The string belongs to the shim and stays
/// valid for the process lifetime.
const char* MsVersion(void);

/// Media file properties of 1..2 input files. Returns 0 on success.
int MsGetMediaFileInfo(const char* const* inputs, int input_count, MsMediaInfo* out);

/// Create a stitch job for `params`; NULL when the request is invalid or the
/// SDK refuses it. The job is driven by MsStitchJobStart/Wait/Progress/Done/
/// Cancel and released by MsStitchJobFree.
void* MsStitchJobNew(const MsStitchParams* params);

/// Set the SDK callbacks and start the stitch (asynchronous: StartStitch
/// returns while the SDK works on its own threads). Returns 0 on success.
int MsStitchJobStart(void* job);

/// Block until the stitch finishes or is cancelled. Returns 0 on success,
/// -2 when cancelled, and the SDK's error code otherwise.
int MsStitchJobWait(void* job);

/// The last progress percentage the SDK reported, 0..100.
int MsStitchJobProgress(const void* job);

/// Whether the job finished (success, error or cancel).
int MsStitchJobDone(const void* job);

/// The SDK's last error text, or NULL when it reported none. Owned by the job.
const char* MsStitchJobError(const void* job);

/// Cancel from any thread; MsStitchJobWait then reports the cancellation.
void MsStitchJobCancel(void* job);

/// Release the job. Call it after the job is done and no longer in use.
void MsStitchJobFree(void* job);

#ifdef __cplusplus
}
#endif