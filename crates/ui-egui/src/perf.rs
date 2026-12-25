//! `perf.stats` in the app: the engine's counters (decoder / GOP cache, jobs) plus playback
//! (shown / dropped frames), the frame workers (decode and render ms per job, request hit rate,
//! cache use), UI frame rate and process CPU time. Readable over the control channel
//! (`perf.stats`, or `engine.execute {"command": "perf.stats"}`) and MCP `command_run`.

use serde_json::{Value, json};

use crate::{FilmcraftApp, FrameKey};

/// A changed frame key starts a fresh request, including revision and scale.
/// Matching the monitor texture is a submission proxy, not a display fence.
#[derive(Default)]
pub(crate) struct PictureStats {
    requested: bool,
    key: Option<FrameKey>,
    pending: Option<web_time::Instant>,
    requests: u64,
    matched: u64,
    superseded: u64,
    stand_in_passes: u64,
    empty_passes: u64,
    match_ns: u64,
    last_match_ns: Option<u64>,
}

impl PictureStats {
    pub(crate) fn request(&mut self, key: FrameKey) {
        self.requested = true;
        if self.key != Some(key) {
            self.requests += 1;
            self.superseded += u64::from(self.pending.is_some());
            self.key = Some(key);
            self.pending = Some(web_time::Instant::now());
        }
    }

    pub(crate) fn finish_pass(&mut self, failed: bool, discarded: bool) {
        let requested = std::mem::take(&mut self.requested);
        if failed || (!discarded && !requested) {
            self.key = None;
            self.superseded += u64::from(self.pending.take().is_some());
        }
    }

    pub(crate) fn picture(&mut self, shown: Option<FrameKey>) {
        if shown.is_none() {
            self.empty_passes += 1;
        } else if shown != self.key {
            self.stand_in_passes += 1;
        } else if let Some(since) = self.pending.take() {
            let ns = since.elapsed().as_nanos() as u64;
            self.match_ns += ns;
            self.last_match_ns = Some(ns);
            self.matched += 1;
        }
    }

    fn json(&self) -> Value {
        json!({
            "requests": self.requests, "matched": self.matched, "superseded": self.superseded,
            "standInPasses": self.stand_in_passes, "emptyPasses": self.empty_passes,
            "requestToTextureNs": self.match_ns, "lastRequestToTextureNs": self.last_match_ns,
            "pendingNs": self.pending.map(|t| t.elapsed().as_nanos() as u64),
        })
    }
}

/// CPU payload queued through egui. This does not imply physical bus traffic.
#[derive(Default)]
struct TextureStats {
    uploads: u64,
    bytes: u64,
    host_ns: u64,
}

impl TextureStats {
    fn json(&self) -> Value {
        json!({"uploads": self.uploads, "bytes": self.bytes, "hostNs": self.host_ns})
    }
}

#[derive(Default)]
pub(crate) struct MonitorStats {
    pub(crate) program: PictureStats,
    pub(crate) source: PictureStats,
    program_textures: TextureStats,
    source_textures: TextureStats,
    comparison_textures: TextureStats,
    export_preview: TextureStats,
    pub(crate) submits: u64,
    pub(crate) submit_ns: u64,
    pub(crate) cpu_images: u64,
    pub(crate) bindings: u64,
    pub(crate) binding_ns: u64,
    pub(crate) binding_reuses: u64,
    pub(crate) same_key_hits: u64,
    pub(crate) gpu_failures: u64,
}

impl MonitorStats {
    pub(crate) fn cpu_upload(&mut self, name: &str, bytes: usize, elapsed: std::time::Duration) {
        let totals = if name == "export-preview" {
            &mut self.export_preview
        } else if name.contains("-ref") {
            &mut self.comparison_textures
        } else if name.starts_with("monitor-program") {
            &mut self.program_textures
        } else if name.starts_with("monitor-source") {
            &mut self.source_textures
        } else {
            return;
        };
        totals.uploads += 1;
        totals.bytes += bytes as u64;
        totals.host_ns += elapsed.as_nanos() as u64;
    }
}

pub fn stats(app: &FilmcraftApp) -> Value {
    let mut v = filmcraft_engine::perf::stats(&app.session);
    let (shown, dropped) = app.playback.meter.counts();
    let excluding_end_frames = app.playback.meter.excluding_end_frames().map(|(shown, dropped, no_refresh)| {
        json!({
            "shown": shown,
            "dropped": dropped,
            "droppedWithoutRefresh": no_refresh,
            "droppedWithoutExactPicture": dropped - no_refresh,
        })
    });
    let (images, image_bytes, plans, plan_bytes) = app.frames.cache_entries();
    let (evicted, evicted_bytes) = app.frames.plan_evictions();
    v["playback"] = json!({
        "playing": app.playback.playing,
        "speed": app.playback.speed,
        "shown": shown,
        "dropped": dropped,
        "excludingEndFrames": excluding_end_frames,
        "droppedWithoutRefresh": app.playback.meter.no_refresh,
        "droppedWithoutExactPicture": dropped.saturating_sub(app.playback.meter.no_refresh),
        "dropRate": if shown + dropped == 0 { 0.0 } else { dropped as f64 / (shown + dropped) as f64 },
        "resolution": app.ui.program.res.label(),
        "cpuPreview": app.ui.program.cpu_preview.label(),
        "shownScale": app.program_picture().map(|k| k.size as f64 / 1000.0),
        "shownDraft": app.program_picture().map(|k| k.draft),
        "draftDecode": app.session.prefs.playback.draft_decode,
    });
    #[cfg(not(target_arch = "wasm32"))]
    {
        let sr = app.audio.as_ref().map_or(0, |a| a.sample_rate());
        v["playback"]["audio"] = app.playback.audio_stats.to_json(sr);
    }
    let mut frames = app.frames.stats().to_json();
    frames["boundTimelineTiles"] = json!(app.gpu.as_ref().map_or(0, |gpu| gpu.tiles.len()));
    frames["workers"] = json!(app.frames.workers());
    frames["queued"] = json!(app.frames.queue_len());
    frames["renderCostMs"] = json!(app.frames.render_cost() * 1e3);
    frames["cache"] = json!({
        "images": images, "imageMB": image_bytes as f64 / 1e6, "plans": plans, "planMB": plan_bytes as f64 / 1e6,
        "planEvictions": evicted, "evictedPlanBytes": evicted_bytes,
    });
    v["frames"] = frames;
    v["gpu"] = app.gpu.as_ref().map_or(Value::Null, |g| {
        let (reads, bytes) = g.compositor.readback_stats();
        json!({
            "planeUploads": g.compositor.plane_uploads,
            "reusedUploads": g.compositor.upload_hits,
            "readbacks": reads,
            "readbackBytes": bytes,
            "uploadedBytes": g.compositor.uploaded_bytes,
            "residentNv12Layers": g.compositor.resident_layers,
            "compositionGpuFrames": g.compositor.composition_frames,
            "compositionSourceUploadBytes": g.compositor.composition_upload_bytes,
            "compositionCpuFallbacks": g.compositor.composition_fallbacks,
            "transitions": g.compositor.gpu_transitions,
            "cpuTransitions": g.compositor.cpu_transitions,
            "adjustments": g.compositor.gpu_adjustments,
            "cpuAdjustments": g.compositor.cpu_adjustments,
            "submitMs": g.last_ms,
        })
    });
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(worker) = app.gpu.as_ref().and_then(|g| g.worker.as_ref()) {
        let c = worker.counts();
        for (field, extra) in [
            ("planeUploads", c.uploads),
            ("reusedUploads", c.hits),
            ("readbacks", c.reads),
            ("readbackBytes", c.read_bytes),
            ("uploadedBytes", c.bytes),
            ("residentNv12Layers", c.layers),
            ("compositionGpuFrames", c.composition_frames),
            ("compositionSourceUploadBytes", c.composition_upload_bytes),
            ("compositionCpuFallbacks", c.composition_fallbacks),
        ] {
            v["gpu"][field] = json!(v["gpu"][field].as_u64().unwrap_or_default() + extra);
        }
        v["gpu"]["playbackWorker"] = json!({"sparseWindows":c.sparse_windows,"audioTwoFrameSteps":c.audio_jumps,"retainedPredictions":c.retained,"maxBoundaryOverrunMs":c.max_overrun.seconds()*1000.0,"peakReady":c.peak_ready,"extendedReady":c.extended_ready,"extendedDisplayed":c.extended_used,"peakReservedBytes":c.peak_bytes,"reservedBytes":app.frames.prediction_charge().load(std::sync::atomic::Ordering::Acquire),"submitted":c.submitted,"reusedPictures":c.reused,"displayed":c.used,"discarded":c.discarded,"declined":c.rejected,"submitNs":c.submit_ns,"residentLayers":c.layers});
    }
    if let Some(g) = &app.gpu {
        let timing = g.compositor.preview_timing_counters();
        if !timing.is_empty() {
            v["gpu"]["previewTiming"] = timing.into_iter().map(|(key, value)| (key.to_owned(), Value::from(value))).collect::<serde_json::Map<_, _>>().into();
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), feature = "linked-preview"))]
    if let Some(g) = &app.gpu {
        g.link.report(&mut v["gpu"]);
    }
    // the Program monitor's picture against what is due: how far a drag or a scrub is ahead of it
    let m = &app.monitor_stats;
    v["monitor"] = json!({
        "program": m.program.json(),
        "source": m.source.json(),
        "cpuTextures": {
            "program": m.program_textures.json(), "source": m.source_textures.json(),
            "comparison": m.comparison_textures.json(), "exportPreview": m.export_preview.json(),
        },
        "nativeTextures": {
            "submits": m.submits, "submitNs": m.submit_ns, "cpuImagePlans": m.cpu_images,
            "bindings": m.bindings, "bindingNs": m.binding_ns, "bindingReuses": m.binding_reuses,
            "sameKeyHits": m.same_key_hits, "gpuFailures": m.gpu_failures,
        },
        "frame": app.program_picture().map(|k| k.frame),
        "revision": app.program_picture().map(|k| k.revision),
        "projectRevision": app.session.render_revision(),
        "playheadFrame": app.session.active_sequence().map(|q| q.settings.frame_rate.frame_at(app.session.playhead())),
    });
    v["ui"] = json!({"fps": app.fps, "frameMs": if app.fps > 0.0 { 1000.0 / app.fps as f64 } else { 0.0 }});
    #[cfg(any(windows, target_os = "linux"))]
    if cfg!(windows) || app.presentation.benchmark.enabled() {
        v["ui"]["mailboxTargetFps"] = json!(app.presentation.limit());
        if app.presentation.benchmark.enabled() {
            v["ui"]["presentationBenchmark"] = app.presentation.benchmark.stats(app.presentation.active());
        }
    }
    v["process"] = json!({"cpuS": crate::frames::process_cpu_time().map(|d| d.as_secs_f64())});
    v
}

#[test]
fn picture_request_expires_when_monitor_closes_or_draw_fails() {
    let key = FrameKey { target: crate::frames::Target::Sequence(filmcraft_project::ItemId(1)), frame: 1, size: 1000, revision: 1, draft: false };
    let mut stats = PictureStats::default();
    stats.request(key);
    stats.finish_pass(false, false);
    stats.finish_pass(false, true);
    assert!(stats.pending.is_some());
    stats.finish_pass(false, false);
    assert!(stats.pending.is_none());
    stats.request(key);
    stats.finish_pass(true, false);
    assert!(stats.pending.is_none());
    stats.request(key);
    stats.picture(Some(key));
    assert_eq!(stats.matched, 1);
    assert_eq!(stats.superseded, 2);
}
