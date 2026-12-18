//! `perf.stats`: performance counters an agent can read (headless engine part). The desktop UI
//! extends the same query with playback, frame-worker and UI timings (`ui-egui` `perf.rs`).

use serde_json::{Value, json};

use crate::Session;

/// Decoder / GOP-cache counters since the process started (they only grow: diff two readings to
/// measure an interval).
pub fn decode_json() -> Value {
    let g = filmcraft_codecs::gop_stats();
    let hw = filmcraft_codecs::hw::hw_stats();
    let declines = filmcraft_codecs::hw::hw_declines();
    json!({
        "requests": g.hits + g.misses,
        "cacheHits": g.hits,
        "cacheMisses": g.misses,
        "cacheHitRate": g.hit_rate(),
        "seeks": g.seeks,
        "samplesDecoded": g.decoded,
        "samplesSkipped": g.skipped,
        "draftFrames": g.draft,
        "h264Threads": filmcraft_codecs::video::h264_threads(),
        "evicted": g.evicted,
        // sources that hold a decoder right now (idle ones give theirs up beyond a cap)
        "liveDecoders": filmcraft_codecs::live_decoders(),
        // decoded frames all sources hold, and the budget idle sources are trimmed to
        "cacheMB": filmcraft_codecs::cached_bytes() as f64 / 1e6,
        "cacheBudgetMB": filmcraft_codecs::FRAME_BUDGET as f64 / 1e6,
        // decoded animated GIF / APNG frames all sources hold, and the budget they are evicted down to
        "animatedCacheMB": filmcraft_media::animated::cached_bytes() as f64 / 1e6,
        "animatedBudgetMB": filmcraft_media::animated::ANIMATED_BUDGET as f64 / 1e6,
        // plane buffers of evicted frames waiting for the next decoded pictures, and how many
        // planes were decoded into a recycled buffer
        "planePoolMB": filmcraft_frame::pool::stats().idle_bytes as f64 / 1e6,
        "planesReused": filmcraft_frame::pool::stats().reused,
        "decodeMs": g.decode_ns as f64 / 1e6,
        "decodeMsPerSample": g.decode_ms_per_sample(),
        "framesDecoded": g.frames,
        // Settings ▸ Playback ▸ Hardware decoding: pictures from OS hardware decoders vs ours,
        // hardware decoders created, streams handed to software up front, mid-stream fallbacks.
        "hardware": {
            "enabled": filmcraft_codecs::hw::hardware_decoding(),
            // the OS decoder backend registered at startup (null where there is none)
            "backend": filmcraft_codecs::hw::hw_backend(),
            "frames": hw.frames,
            "softwareFrames": g.frames.saturating_sub(hw.frames),
            "sessions": hw.sessions,
            "declined": hw.declined,
            "fallbacks": hw.fallbacks,
            // why: one entry per distinct cause of `declined` and `fallbacks`, first seen first
            "reasons": declines.causes.iter().map(|c| json!({
                "backend": c.backend,
                "codec": c.codec,
                "width": c.width,
                "height": c.height,
                "reason": c.reason,
                "midStream": c.mid_stream,
                "count": c.count,
            })).collect::<Vec<_>>(),
            // events whose cause is not listed: the list keeps a fixed number of distinct causes
            "reasonsOmitted": declines.omitted,
        },
    })
}

type GpuCounters = fn() -> Vec<(&'static str, u64)>;
static EXPORT_GPU: std::sync::OnceLock<GpuCounters> = std::sync::OnceLock::new();

/// The app installs the GPU provider alongside its export renderer. A headless
/// engine with no renderer reports null instead of misleading zeroes.
pub fn register_export_gpu_counters(read: GpuCounters) {
    let _ = EXPORT_GPU.set(read);
}

static VIDEO: std::sync::OnceLock<GpuCounters> = std::sync::OnceLock::new();

/// Decoder and encoder boundaries also include work outside export.
pub fn register_video_counters(read: GpuCounters) {
    let _ = VIDEO.set(read);
}

fn video_json() -> Option<serde_json::Map<String, Value>> {
    Some(VIDEO.get()?().into_iter().map(|(name, n)| (name.to_owned(), json!(n))).collect())
}

fn gpu_json() -> Option<Value> {
    let read = EXPORT_GPU.get()?;
    let mut gpu: serde_json::Map<String, Value> = read().into_iter().map(|(name, n)| (name.to_owned(), json!(n))).collect();
    let stats = filmcraft_export::gpu_render_stats();
    gpu.insert("rendererFrames".into(), json!(stats.frames));
    gpu.insert("fallbacks".into(), json!(stats.fallbacks));
    gpu.insert("lockWaitNs".into(), json!(filmcraft_export::export_lock_wait().as_nanos()));
    Some(Value::Object(gpu))
}

/// Export counters: pictures encoded by hardware encoders, sessions, declined requests; and the wall
/// time of each export stage in milliseconds (`stages`: setup, loudness, render, encode with its
/// `convert` part, audio, mux, finish, wait), summed over the exports of this process (diff two readings).
/// Render and encode overlap (the next batch renders while this one is encoded), so their sum can exceed
/// the export's wall time; `waitMs` is the encoding side's idle wait for the render.
pub fn export_json() -> Value {
    let hw = filmcraft_export::hw_encode_stats();
    let stages: serde_json::Map<String, Value> =
        filmcraft_export::stage_times().into_iter().map(|(s, ns)| (format!("{}Ms", s.name()), json!(ns as f64 / 1e6))).collect();
    json!({"hardware": {"frames": hw.frames, "residentFrames": hw.resident_frames, "sessions": hw.sessions, "declined": hw.declined}, "stages": stages, "gpu": gpu_json()})
}

/// Optional counter stream for synchronous exports where another command cannot
/// run until completion. Only the sampler writes to stderr. No media or paths.
#[cfg(not(target_arch = "wasm32"))]
pub struct Trace {
    stop: std::sync::mpsc::Sender<()>,
    finished: std::sync::mpsc::Receiver<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Trace {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        // A pipe reader can stop draining stderr at any time. Give the sampler
        // a chance to write the last sample, but never join a blocked writer.
        let _ = self.finished.recv_timeout(std::time::Duration::from_millis(100));
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn trace_from_env() -> Option<Trace> {
    let period = std::env::var("CRAFT_GPU_TRACE_MS").ok()?.parse::<u64>().ok()?.clamp(50, 60_000);
    start_trace(period, std::io::stderr())
}

#[cfg(not(target_arch = "wasm32"))]
fn start_trace(period: u64, mut output: impl std::io::Write + Send + 'static) -> Option<Trace> {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let (tx, rx) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let start = Instant::now();
    std::thread::Builder::new()
        .name("gpu-counters".into())
        .spawn(move || {
            // Disconnect on every return path, including a failed write.
            let _done = done;
            let mut last = false;
            loop {
                let hw = filmcraft_codecs::hw::hw_stats();
                let sample = json!({
                    "app": "filmcraft", "elapsedNs": start.elapsed().as_nanos(), "final": last,
                    "export": export_json(), "videoTransfers": video_json(),
                    "decodeHardware": {"frames": hw.frames, "fallbacks": hw.fallbacks, "declined": hw.declined},
                });
                if writeln!(output, "CRAFT_GPU {sample}").is_err() || last {
                    return;
                }
                last = !matches!(rx.recv_timeout(Duration::from_millis(period)), Err(mpsc::RecvTimeoutError::Timeout));
            }
        })
        .map_err(|e| log::warn!("GPU diagnostics unavailable: {e}"))
        .ok()?;
    Some(Trace { stop: tx, finished })
}

/// The engine's `perf.stats`.
pub fn stats(s: &Session) -> Value {
    let running = s.jobs.iter().filter(|j| j.result.lock().map(|r| r.is_none()).unwrap_or(false)).count();
    json!({
        "decode": decode_json(),
        "videoTransfers": video_json(),
        "export": export_json(),
        "media": {"openSources": s.media.open_sources()},
        "jobs": {"total": s.jobs.len(), "running": running},
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn trace_can_shut_down_while_the_sink_is_blocked() {
        use std::{io, sync::mpsc, time::Duration};

        struct Blocked(mpsc::Sender<()>, mpsc::Receiver<()>);
        impl io::Write for Blocked {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                self.0.send(()).unwrap();
                let _ = self.1.recv();
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let (entered, writing) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let trace = super::start_trace(1000, Blocked(entered, blocked)).unwrap();
        writing.recv_timeout(Duration::from_secs(10)).unwrap();
        let (done, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            drop(trace);
            let _ = done.send(());
        });
        // The owner must return before we let the sink make progress.
        stopped.recv_timeout(Duration::from_secs(10)).unwrap();
        release.send(()).unwrap();
    }

    #[test]
    fn perf_stats_query_reports_decode_counters() {
        let mut s = Session::default();
        assert!(s.execute("perf.stats", json!({})).is_ok(), "available without a project");
        s.execute("file.openDemoProject", json!({})).unwrap();
        let undo = s.history.undo.len();
        let v = s.execute("perf.stats", json!({})).unwrap();
        for k in [
            "requests",
            "cacheHitRate",
            "seeks",
            "samplesDecoded",
            "samplesSkipped",
            "draftFrames",
            "h264Threads",
            "decodeMs",
            "decodeMsPerSample",
            "framesDecoded",
            "liveDecoders",
            "cacheMB",
            "cacheBudgetMB",
            "animatedCacheMB",
            "animatedBudgetMB",
            "planePoolMB",
            "planesReused",
        ] {
            assert!(v["decode"][k].is_number(), "decode.{k} in {v}");
        }
        for k in ["frames", "softwareFrames", "sessions", "declined", "fallbacks", "reasonsOmitted"] {
            assert!(v["decode"]["hardware"][k].is_number(), "decode.hardware.{k} in {v}");
        }
        assert!(v["decode"]["hardware"]["enabled"].is_boolean());
        assert!(v["decode"]["hardware"]["backend"].is_null() || v["decode"]["hardware"]["backend"].is_string());
        for k in ["frames", "sessions", "declined"] {
            assert!(v["export"]["hardware"][k].is_number(), "export.hardware.{k} in {v}");
        }
        for k in ["setupMs", "loudnessMs", "renderMs", "encodeMs", "convertMs", "audioMs", "muxMs", "finishMs", "waitMs"] {
            assert!(v["export"]["stages"][k].is_number(), "export.stages.{k} in {v}");
        }
        assert!(v["media"]["openSources"].is_number());
        assert_eq!(v["jobs"]["running"], json!(0));
        assert_eq!(s.history.undo.len(), undo, "a query adds no undo step");
    }

    /// `decode.hardware.reasons` says why a stream was decoded in software: what the decoder
    /// that turned it down gave as its reason, with the stream it was. The list is the
    /// process's and bounded; an event past the bound is in `reasonsOmitted`.
    #[test]
    fn perf_stats_reports_why_a_stream_was_decoded_in_software() {
        use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};
        let mut s = Session::default();
        // a picture size nothing else in this process decodes
        let entry = SampleEntry::video(FourCc(*b"avc1"), CodecConfig::Avc(Default::default()), 1234, 678);
        let read = |s: &mut Session| {
            let v = s.execute("perf.stats", json!({})).unwrap();
            let hw = &v["decode"]["hardware"];
            let mine: Vec<_> = hw["reasons"].as_array().unwrap().iter().filter(|r| r["width"] == json!(1234) && r["height"] == json!(678)).cloned().collect();
            (mine, hw["reasonsOmitted"].as_u64().unwrap(), hw["declined"].as_u64().unwrap())
        };
        let (mine, omitted, declined) = read(&mut s);
        assert!(mine.is_empty(), "{mine:?}");
        filmcraft_codecs::hw::note_hw_declined_because("A decoder", &entry, "profile not supported");
        let (mine, omitted_after, declined_after) = read(&mut s);
        assert!(declined_after > declined);
        match &mine[..] {
            [r] => {
                assert_eq!(r["backend"], json!("A decoder"));
                assert_eq!(r["codec"], json!("h264"));
                assert_eq!(r["reason"], json!("profile not supported"));
                assert_eq!(r["midStream"], json!(false));
                assert_eq!(r["count"], json!(1));
            }
            [] => assert!(omitted_after > omitted, "not listed: counted as omitted"),
            more => panic!("one cause, listed once: {more:?}"),
        }
    }
}
