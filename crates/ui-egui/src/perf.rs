//! `perf.stats` in the app: the engine's counters (decoder / GOP cache, jobs) plus playback
//! (shown / dropped frames), the frame workers (decode and render ms per job, request hit rate,
//! cache use), UI frame rate and process CPU time. Readable over the control channel
//! (`perf.stats`, or `engine.execute {"command": "perf.stats"}`) and MCP `command_run`.

use serde_json::{Value, json};

use crate::FilmcraftApp;

pub fn stats(app: &FilmcraftApp) -> Value {
    let mut v = filmcraft_engine::perf::stats(&app.session);
    let (shown, dropped) = app.playback.meter.counts();
    let (images, image_bytes, plans, plan_bytes, plan_bytes_by_kind) = app.frames.cache_entries();
    v["playback"] = json!({
        "playing": app.playback.playing,
        "speed": app.playback.speed,
        "shown": shown,
        "dropped": dropped,
        "dropRate": if shown + dropped == 0 { 0.0 } else { dropped as f64 / (shown + dropped) as f64 },
        "resolution": app.ui.program.res.label(),
        "draftDecode": app.session.prefs.playback.draft_decode,
    });
    #[cfg(not(target_arch = "wasm32"))]
    {
        let sr = app.audio.as_ref().map_or(0, |a| a.sample_rate());
        v["playback"]["audio"] = app.playback.audio_stats.to_json(sr);
    }
    let mut frames = app.frames.stats().to_json();
    frames["workers"] = json!(app.frames.workers());
    frames["queued"] = json!(app.frames.queue_len());
    frames["renderCostMs"] = json!(app.frames.render_cost() * 1e3);
    // one total hides which shape fills the cache: a whole CPU image at the sequence's size and a
    // layer stack at the preview scale are counted together, so the split is reported too
    frames["cache"] = json!({
        "images": images,
        "imageMB": image_bytes as f64 / 1e6,
        "plans": plans,
        "planMB": plan_bytes as f64 / 1e6,
        "planMBByKind": {
            "image": plan_bytes_by_kind[0] as f64 / 1e6,
            "layers": plan_bytes_by_kind[1] as f64 / 1e6,
            "composite": plan_bytes_by_kind[2] as f64 / 1e6,
        },
    });
    v["frames"] = frames;
    v["gpu"] = app.gpu.as_ref().map_or(Value::Null, |g| {
        json!({
            "uploadedBytes": g.compositor.uploaded_bytes,
            "transitions": g.compositor.gpu_transitions,
            "cpuTransitions": g.compositor.cpu_transitions,
            "adjustments": g.compositor.gpu_adjustments,
            "cpuAdjustments": g.compositor.cpu_adjustments,
            "submitMs": g.last_ms,
            "presentMs": g.present_ms,
            "uploadMs": g.compositor.split_ms[0],
            "recordMs": g.compositor.split_ms[1],
            "queueMs": g.compositor.split_ms[2],
            "uploads": g.compositor.uploads_len(),
            "uploadMB": g.compositor.uploads_bytes() as f64 / 1e6,
        })
    });
    // the Program monitor's picture against what is due: how far a drag or a scrub is ahead of it
    v["monitor"] = json!({
        "frame": app.program_picture().map(|k| k.frame),
        "revision": app.program_picture().map(|k| k.revision),
        "projectRevision": app.session.revision,
        "playheadFrame": app.session.active_sequence().map(|q| q.settings.frame_rate.frame_at(app.session.playhead())),
    });
    // egui textures kept by name (monitor stand-ins, thumbnails, export preview): their pixels are
    // process memory too, and nothing else counts them
    let (tex_n, tex_bytes) = app
        .textures
        .values()
        .map(|(_, t)| {
            let s = t.size_vec2();
            (1usize, (s.x as usize).saturating_mul(s.y as usize).saturating_mul(4))
        })
        .fold((0usize, 0usize), |(n, b), (n2, b2)| (n + n2, b + b2));
    v["ui"] = json!({
        "fps": app.fps,
        "frameMs": if app.fps > 0.0 { 1000.0 / app.fps as f64 } else { 0.0 },
        "textures": tex_n,
        "textureMB": tex_bytes as f64 / 1e6,
    });
    v["process"] = json!({"cpuS": crate::frames::process_cpu_time().map(|d| d.as_secs_f64())});
    v
}
