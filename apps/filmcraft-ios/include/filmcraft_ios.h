// FilmCraft engine C ABI for the iPad app (apps/filmcraft-ios/src/ffi.rs).
//
// Ownership: free strings with fc_string_free, frames with fc_frame_release, buffers with
// fc_buffer_free, audio handles with fc_audio_free and the host with fc_host_free.
// Calls returning JSON answer {"ok":true,"result":...} or {"ok":false,"error":"..."}.

#ifndef FILMCRAFT_IOS_H
#define FILMCRAFT_IOS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct FcHost FcHost;
typedef struct FcFrame FcFrame;
typedef struct FcBuffer FcBuffer;
typedef struct FcAudio FcAudio;

// Engine
FcHost *fc_host_new(const char *config_json, char **error);
void fc_host_free(FcHost *host);
char *fc_execute(const FcHost *host, const char *command, const char *params_json);
char *fc_call(const FcHost *host, const char *method, const char *params_json);
void fc_string_free(char *s);
int64_t fc_player_time(const FcHost *host);  // ticks, INT64_MIN while stopped

// Frames: RGBA8, width * 4 bytes per row
const FcFrame *fc_frame_get(const FcHost *host, const char *request_json);
uint32_t fc_frame_width(const FcFrame *frame);
uint32_t fc_frame_height(const FcFrame *frame);
const uint8_t *fc_frame_pixels(const FcFrame *frame);
uint64_t fc_frame_id(const FcFrame *frame);
int64_t fc_frame_time(const FcFrame *frame);
uint8_t fc_frame_gpu(const FcFrame *frame);
void fc_frame_release(const FcFrame *frame);

// Scopes (premultiplied RGBA8) and waveform peaks ((min, max) float pairs)
FcBuffer *fc_scope(const FcHost *host, const char *request_json, uint32_t *width, uint32_t *height);
FcBuffer *fc_peaks(const FcHost *host, uint64_t item, uint32_t stream, size_t *count);
const uint8_t *fc_buffer_data(const FcBuffer *buffer);
size_t fc_buffer_len(const FcBuffer *buffer);
void fc_buffer_free(FcBuffer *buffer);

// Audio output (the render callback is real-time safe)
const FcAudio *fc_audio_new(const FcHost *host);
void fc_audio_free(const FcAudio *audio);
void fc_audio_configure(const FcAudio *audio, uint32_t sample_rate, uint32_t channels, double latency_seconds);
void fc_audio_render(const FcAudio *audio, float *interleaved, size_t frames, uint32_t channels);

#ifdef __cplusplus
}
#endif

#endif
