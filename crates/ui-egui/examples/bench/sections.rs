//! The benchmark sections. Each returns one JSON row per measured case.

use std::sync::Arc;
use std::time::{Duration, Instant};

use filmcraft_engine::Session;
use filmcraft_project::{ItemId, Project, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use filmcraft_ui_egui::frames::{FrameServer, process_cpu_time};
use serde_json::{Value, json};

use crate::Opts;
use crate::fixtures::fixture;
use crate::playback::{self, Bench, Display, load_avg, ms, pct};

/// The GPU export frame renderer factory the bench registers for the export section (the app and
/// CLI register the same thing at startup): filmcraft-gpu's off-screen compositor behind
/// filmcraft-export's frame-renderer hook.
fn gpu_export_frame_renderer_factory() -> Option<Box<dyn filmcraft_export::FrameRenderer>> {
    struct R(filmcraft_gpu::ExportRenderer);
    impl filmcraft_export::FrameRenderer for R {
        fn render(
            &mut self,
            project: &filmcraft_project::Project,
            seq: ItemId,
            t: Tick,
            opts: filmcraft_render::RenderOptions,
            sources: &dyn filmcraft_render::SourceProvider,
        ) -> Option<filmcraft_render::Image> {
            self.0.render(project, seq, t, opts, sources)
        }

        fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
            self.0.caps()
        }

        fn supports_rgba8_placement(&self) -> bool {
            true
        }

        fn render_rgba8(
            &mut self,
            project: &filmcraft_project::Project,
            seq: ItemId,
            t: Tick,
            opts: filmcraft_render::RenderOptions,
            sources: &dyn filmcraft_render::SourceProvider,
        ) -> Option<(usize, usize, Vec<u8>)> {
            self.0.render_rgba8(project, seq, t, opts, sources)
        }

        fn supports_yuv420(&self) -> bool {
            true
        }

        fn render_yuv420(
            &mut self,
            layout: filmcraft_export::Yuv420Layout,
            project: &filmcraft_project::Project,
            seq: ItemId,
            t: Tick,
            opts: filmcraft_render::RenderOptions,
            sources: &dyn filmcraft_render::SourceProvider,
        ) -> Option<(usize, usize, filmcraft_export::Yuv420Frame)> {
            match layout {
                filmcraft_export::Yuv420Layout::I420 => {
                    self.0.render_i420(project, seq, t, opts, sources).map(|(w, h, data)| (w, h, filmcraft_export::Yuv420Frame::I420(data)))
                }
                filmcraft_export::Yuv420Layout::Nv12 => self
                    .0
                    .render_nv12_mapped(project, seq, t, opts, sources)
                    .map(|(w, h, stride, bytes)| (w, h, filmcraft_export::Yuv420Frame::Nv12 { stride, bytes: Box::new(bytes) })),
            }
        }
    }
    filmcraft_gpu::ExportRenderer::new().map(|r| Box::new(R(r)) as Box<dyn filmcraft_export::FrameRenderer>)
}

fn median(v: &[f64]) -> f64 {
    pct(v, 0.5)
}

fn cpu_now() -> Duration {
    process_cpu_time().unwrap_or_default()
}

// ------------------------------------------------------------------------------------ decode

/// (fixture, codec, size)
const DECODE: &[(&str, &str, &str)] = &[
    ("dec_h264_1080.mp4", "H.264", "1080p"),
    ("dec_h264_2160.mp4", "H.264", "2160p"),
    ("dec_hevc_1080.mp4", "HEVC", "1080p"),
    ("dec_hevc_2160.mp4", "HEVC", "2160p"),
    ("dec_hevc10_2160.mp4", "HEVC Main 10", "2160p"),
    ("dec_vp9_1080.webm", "VP9", "1080p"),
    ("dec_vp9_2160.webm", "VP9", "2160p"),
    ("dec_av1_1080.mp4", "AV1", "1080p"),
    ("dec_av1_2160.mp4", "AV1", "2160p"),
    ("dec_prores_1080.mov", "ProRes 422 HQ", "1080p"),
    ("dec_prores_2160.mov", "ProRes 422 HQ", "2160p"),
];

/// Sequential decode of every frame through the media stack (container source, GOP cache,
/// decoder, frame conversion), as playback reads a clip. A fresh source per repeat.
pub fn decode(o: &Opts) -> Vec<Value> {
    let mut rows = Vec::new();
    for &(name, codec, size) in DECODE.iter().filter(|d| o.wants(d.0)) {
        let Some(path) = fixture(name) else {
            eprintln!("decode {name}: skipped (fixture unavailable)");
            continue;
        };
        let bytes: Arc<[u8]> = std::fs::read(&path).expect("read fixture").into();
        let mut fps = Vec::new();
        let mut cpu = Vec::new();
        let mut first = Vec::new();
        let mut frames = 0;
        let mut rate = FrameRate::FPS_23_976;
        let hw0 = filmcraft_codecs::hw::hw_stats();
        for _ in 0..o.repeat {
            let src = match filmcraft_codecs::open_bytes(name, bytes.clone()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("decode {name}: {e}");
                    break;
                }
            };
            rate = src.info().frame_rate();
            let n = rate.frame_at(src.info().duration).max(1);
            let n = if o.quick { n.min(48) } else { n };
            frames = n;
            let (t0, c0) = (Instant::now(), cpu_now());
            for f in 0..n {
                if let Err(e) = src.video_frame(filmcraft_media::FrameRequest::full(rate.tick_of(f))) {
                    eprintln!("decode {name} frame {f}: {e}");
                    break;
                }
                if f == 0 {
                    first.push(ms(t0.elapsed()));
                }
            }
            let dt = t0.elapsed().as_secs_f64();
            fps.push(n as f64 / dt);
            cpu.push(ms(cpu_now() - c0) / n as f64);
        }
        if fps.is_empty() {
            continue;
        }
        let best = fps.iter().cloned().fold(0.0, f64::max);
        let hw = filmcraft_codecs::hw::hw_stats();
        let row = json!({
            "fixture": name, "codec": codec, "size": size, "frames": frames,
            "fps": best, "fps_min": fps.iter().cloned().fold(f64::MAX, f64::min), "fps_runs": fps,
            "cpu_ms_per_frame": median(&cpu), "first_frame_ms": median(&first), "realtime": best / rate.as_f64(),
            "decode_threads": rayon::current_num_threads(), "load": load_avg(),
            // OS hardware decoder activity during this row: pictures, decoders created, mid-stream
            // fallbacks, streams handed to software (all zero with --hw off)
            "hw_frames": hw.frames - hw0.frames, "hw_sessions": hw.sessions - hw0.sessions,
            "hw_fallbacks": hw.fallbacks - hw0.fallbacks, "hw_declined": hw.declined - hw0.declined,
        });
        eprintln!("decode {name}: {best:.1} fps");
        rows.push(row);
    }
    rows
}

// ------------------------------------------------------------------------------------ seek

/// Cold seeks through the media stack, the three catch-up modes interleaved per target so they
/// see the same machine load: `full` (decode every picture from the keyframe), `keep 2 s` (what a
/// scrub request does: skip non-reference pictures more than 2 s before the target) and `late`
/// (playback catching up: skip every non-reference picture before the target). A fresh source per
/// seek (cold GOP cache). CPU time and samples decoded do not depend on load; wall time does.
pub fn seek(o: &Opts) -> Vec<Value> {
    let seeks = if o.quick { 4 } else { 12 };
    let modes: [(&str, Option<Tick>); 3] = [("full", None), ("keep 2 s", Some(Tick::from_seconds_f64(2.0))), ("late", Some(Tick::ZERO))];
    let mut rows = Vec::new();
    for name in ["a1080.mp4", "a2160.mp4", "hevc2160.mp4"].into_iter().filter(|n| o.wants(n)) {
        let Some(path) = fixture(name) else {
            eprintln!("seek {name}: skipped (fixture unavailable)");
            continue;
        };
        let bytes: Arc<[u8]> = std::fs::read(&path).expect("read fixture").into();
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let (mut wall, mut cpu, mut dec, mut skip) = ([vec![], vec![], vec![]], [vec![], vec![], vec![]], [0u64; 3], [0u64; 3]);
        for _ in 0..seeks {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            for (m, (_, margin)) in modes.iter().enumerate() {
                let src = filmcraft_codecs::open_bytes(name, bytes.clone()).expect("open");
                let rate = src.info().frame_rate();
                let n = rate.frame_at(src.info().duration).max(1);
                let t = rate.tick_of((rng % n as u64) as i64);
                let (g0, t0, c0) = (filmcraft_codecs::gop_stats(), Instant::now(), cpu_now());
                filmcraft_media::cancel::with_catch_up(*margin, || src.video_frame(filmcraft_media::FrameRequest::full(t))).expect("frame");
                wall[m].push(ms(t0.elapsed()));
                cpu[m].push(ms(cpu_now() - c0));
                let g = filmcraft_codecs::gop_stats() - g0;
                dec[m] += g.decoded;
                skip[m] += g.skipped;
            }
        }
        for (m, (mode, _)) in modes.iter().enumerate() {
            let row = json!({
                "fixture": name, "mode": mode, "seeks": seeks,
                "p50_ms": pct(&wall[m], 0.5), "p95_ms": pct(&wall[m], 0.95), "cpu_ms_mean": cpu[m].iter().sum::<f64>() / seeks as f64,
                "decoded_per_seek": dec[m] as f64 / seeks as f64, "skipped_per_seek": skip[m] as f64 / seeks as f64, "load": load_avg(),
            });
            eprintln!("seek {name} {mode}: p50 {:.0} ms, CPU {:.0} ms", pct(&wall[m], 0.5), cpu[m].iter().sum::<f64>() / seeks as f64);
            rows.push(row);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ playback

fn new_bench(s: &Session, seconds: f64) -> Bench {
    let server = FrameServer::new(s.media.clone(), s.services.clone(), s.previews.clone(), FrameServer::default_workers());
    server.set_profiling(true);
    Bench { server, refresh_hz: 60.0, seconds, draft: false }
}

/// Program-monitor playback through the real scheduler (see `playback.rs`), frames shown vs
/// dropped over N seconds.
pub fn playback(o: &Opts) -> Vec<Value> {
    let seconds = if o.quick { 4.0 } else { 8.0 };
    // (scenario, resolution, scale, draft decoding)
    let cases: &[(&str, &str, f32, bool)] = &[
        ("h264-1080", "full", 1.0, false),
        ("stack3", "full", 1.0, false),
        ("stack3-blend", "full", 1.0, false),
        ("stack3-fx", "full", 1.0, false),
        ("h264-2160", "full", 1.0, false),
        ("h264-2160", "half", 0.5, false),
        ("h264-2160", "half draft", 0.5, true),
        ("h264-2160", "quarter", 0.25, false),
        ("h264-2160", "quarter draft", 0.25, true),
        ("hevc-2160", "full", 1.0, false),
        ("hevc-2160", "half", 0.5, false),
        ("hevc-2160", "half draft", 0.5, true),
        ("vp9-2160", "full", 1.0, false),
        ("vp9-2160", "half", 0.5, false),
        ("vp9-2160", "half draft", 0.5, true),
        ("av1-2160", "full", 1.0, false),
        ("av1-2160", "half", 0.5, false),
        ("av1-2160", "half draft", 0.5, true),
    ];
    let mut rows = Vec::new();
    for &(scenario, res, scale, draft) in cases.iter().filter(|c| o.wants(&format!("{} {}", c.0, c.1))) {
        let Some((s, seq)) = playback::scenario_session(scenario) else {
            eprintln!("playback {scenario}: skipped (fixtures unavailable)");
            continue;
        };
        let fps = s.project.sequence(seq).map(|q| q.settings.frame_rate.as_f64()).unwrap_or(24.0);
        for rep in 0..o.repeat {
            // A fresh frame server per run: caches start cold, as after opening a project.
            let mut bench = new_bench(&s, seconds);
            bench.draft = draft;
            let mut display = Display::new(o.gpu);
            let path = if display.gpu_available() { "gpu" } else { "cpu" };
            let hw0 = filmcraft_codecs::hw::hw_stats();
            let r = bench.play(&s, seq, &mut display, scale, Tick::ZERO, &format!("{scenario} {res} #{}", rep + 1));
            let mut v = playback::to_json(&r, scenario, res, path);
            let frames = (r.shown + r.dropped).max(1) as f64;
            v["drop_pct"] = json!(100.0 * r.dropped as f64 / frames);
            v["decode_ms"] = json!(r.src_wall.iter().sum::<f64>() / r.jobs.max(1) as f64);
            v["ui_p95_ms"] = json!(pct(&r.present, 0.95));
            v["seeks"] = json!(r.gop.seeks);
            v["skipped"] = json!(r.gop.skipped);
            v["draft_frames"] = json!(r.gop.draft);
            // OS hardware decoder activity during the run (zero with --hw off)
            let hw = filmcraft_codecs::hw::hw_stats();
            v["hw_frames"] = json!(hw.frames - hw0.frames);
            v["hw_sessions"] = json!(hw.sessions - hw0.sessions);
            v["hw_fallbacks"] = json!(hw.fallbacks - hw0.fallbacks);
            v["load"] = json!(r.load);
            v["cores_needed"] = json!(r.process_cpu / frames * fps / 1000.0);
            eprintln!("playback {scenario} {res}: {}/{} shown/dropped (load {})", r.shown, r.dropped, r.load);
            rows.push(v);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ scrub

/// Scrubbing: random seeks and playhead drags at full resolution; time until the exact frame
/// under the playhead is on screen.
pub fn scrub(o: &Opts) -> Vec<Value> {
    let (seeks, drags) = if o.quick { (8, 3) } else { (24, 8) };
    let mut rows = Vec::new();
    for scenario in ["h264-1080", "h264-2160", "hevc-2160"].into_iter().filter(|s| o.wants(s)) {
        let Some((s, seq)) = playback::scenario_session(scenario) else {
            eprintln!("scrub {scenario}: skipped (fixtures unavailable)");
            continue;
        };
        for _ in 0..o.repeat {
            let bench = new_bench(&s, 0.0);
            let mut display = Display::new(o.gpu);
            let r = bench.scrub(&s, seq, &mut display, 1.0, playback::ScrubPlan { seeks, drags, drag_frames: 24, timeout: Duration::from_secs(8) });
            let positions = (seeks + drags) as f64;
            let row = json!({
                "scenario": scenario,
                "direction_probes": r.detail,
                "seek_p50_ms": pct(&r.seek_ms, 0.5), "seek_p95_ms": pct(&r.seek_ms, 0.95), "seek_max_ms": pct(&r.seek_ms, 1.0),
                "settle_p50_ms": pct(&r.settle_ms, 0.5), "settle_p95_ms": pct(&r.settle_ms, 0.95),
                "drag_shown_pct": 100.0 * r.drag_shown as f64 / r.drag_steps.max(1) as f64,
                "timeouts": r.timeouts, "gop_seeks": r.gop.seeks, "decoded": r.gop.decoded, "skipped": r.gop.skipped,
                "decoded_per_seek": r.gop.decoded as f64 / positions, "process_cpu_ms": r.process_cpu_ms, "load": r.load,
            });
            eprintln!("scrub {scenario}: seek p50 {:.0} ms p95 {:.0} ms (load {})", pct(&r.seek_ms, 0.5), pct(&r.seek_ms, 0.95), r.load);
            rows.push(row);
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ big projects

/// A sequence of 20 tracks (12 video, 8 audio) × 50 clips = 1000 clips of the small clip fixture,
/// 1–3 s each with small gaps, varied source in-points. Returns the sequence and its clip count.
pub fn big_sequence(s: &mut Session, item: ItemId, name: &str, seed: u64) -> (ItemId, usize) {
    timeline_sequence(s, item, name, seed, false)
}

fn timeline_sequence(s: &mut Session, item: ItemId, name: &str, seed: u64, everyday: bool) -> (ItemId, usize) {
    let dense = name == "Timeline" && std::env::var("FILMCRAFT_BENCH_DENSE").as_deref() == Ok("1");
    let (video, audio, per_track, source_size) = if dense {
        (12, 8, 500, (640, 360))
    } else if everyday {
        (5, 3, 25, (1920, 1080))
    } else {
        (12, 8, 50, (640, 360))
    };
    let rate = FrameRate::FPS_23_976;
    let src_frames = rate.frame_at(Tick::from_seconds_f64(19.0));
    let mut rng = seed | 1;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    s.edit("bench sequence", |p: &mut Project, st| {
        let settings = SequenceSettings { width: 1920, height: 1080, frame_rate: rate, ..SequenceSettings::default() };
        let seq = p.new_sequence(name, settings, video, audio, None);
        let mut clips = 0;
        for t in 0..video + audio {
            let kind = if t < video { TrackKind::Video } else { TrackKind::Audio };
            let mut at = (next() % 24) as i64;
            let mut items = Vec::new();
            for _ in 0..per_track {
                let len = 24 + (next() % 48) as i64;
                let src_in = (next() % (src_frames - len) as u64) as i64;
                let mut it =
                    p.make_track_item(item, kind, rate.tick_of(at), TimeRange::new(rate.tick_of(src_in), rate.tick_of(len)), rate).expect("track item");
                // "auto" (NaN) Motion points resolve against the frame, as the edit commands do
                for e in &mut it.effects {
                    filmcraft_project::resolve_auto_points(e, (1920, 1080), source_size);
                }
                if dense && kind == TrackKind::Audio {
                    let level = it.effect_mut("volume").unwrap().param_mut("level").unwrap();
                    for (dt, db) in [(0, -9.0), (len / 2, 0.0), (len - 1, -3.0)] {
                        level.put_keyframe(rate.tick_of(src_in + dt), filmcraft_project::ParamValue::Float(db));
                    }
                }
                items.push(it);
                at += len + (next() % 12) as i64;
                clips += 1;
            }
            let q = p.sequence_mut(seq).expect("seq");
            if t < video {
                q.video_tracks[t].items = items;
            } else {
                q.audio_tracks[t - video].items = items;
            }
        }
        st.active_sequence = Some(seq);
        st.open_sequences = vec![seq];
        st.playheads.insert(seq, Tick::ZERO);
        Ok((seq, clips))
    })
    .expect("big sequence")
}

// ------------------------------------------------------------------------------------ timeline UI

struct Ui {
    harness: egui_kittest::Harness<'static, filmcraft_ui_egui::FilmcraftApp>,
    tx: std::sync::mpsc::Sender<filmcraft_ui_egui::control::ControlRequest>,
}

impl Ui {
    fn frame(&mut self) {
        // build_eframe calls raw_input_hook in Harness::step_impl already.
        self.harness.step();
    }

    /// Approximate a 60 Hz native event loop while the pointer is stationary.
    /// Include asynchronous wakeups, but do not force a frame on every tick.
    fn idle(&mut self) -> Value {
        use filmcraft_ui_egui::frames::process_cpu_time;
        let (tx, rx) = std::sync::mpsc::channel();
        self.harness.ctx.set_request_repaint_callback(move |info| {
            if info.viewport_id == egui::ViewportId::ROOT {
                let _ = tx.send((Instant::now(), info.delay));
            }
        });
        let start = Instant::now();
        let cpu = process_cpu_time();
        let initial = self.harness.state().frames.stats();
        let mut frames = 0;
        let mut immediate = 0;
        let mut next = start;
        let end = start + Duration::from_secs(5);
        let mut last = start;
        let mut clock = self.harness.ctx.input(|i| i.time);
        while Instant::now() < end {
            let now = Instant::now();
            let due = next.max(last + Duration::from_secs_f64(1.0 / 60.0)).min(end);
            if now < due {
                if let Ok((at, delay)) = rx.recv_timeout(due - now) {
                    next = next.min(at.checked_add(delay).unwrap_or(end));
                }
                continue;
            }
            clock += (now - last).as_secs_f64();
            last = now;
            self.harness.input_mut().time = Some(clock);
            self.frame();
            frames += 1;
            let out = self.harness.output();
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            immediate += usize::from(delay.is_zero());
            next = Instant::now().checked_add(delay).unwrap_or(end);
            let _ = self.harness.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
        }
        let cost = cpu.zip(process_cpu_time()).map(|(a, b)| ms(b.saturating_sub(a)));
        // RawInput retains explicit time across steps. Resume the harness clock after warm-up.
        self.harness.input_mut().time = None;
        self.harness.ctx.set_request_repaint_callback(|_| {});
        let final_stats = self.harness.state().frames.stats();
        json!({"jobs":final_stats.jobs-initial.jobs,"queued":final_stats.request_misses-initial.request_misses,"source_ms":final_stats.source_ms-initial.source_ms,"elapsed_ms":ms(start.elapsed()),"frames":frames,"immediate":immediate,"process_cpu_ms":cost})
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let (req, reply) = filmcraft_ui_egui::control::ControlRequest::new(method, params.clone());
        self.tx.send(req).expect("control");
        for _ in 0..600 {
            self.frame();
            if let Ok(v) = reply.try_recv() {
                return v;
            }
        }
        panic!("no reply to {method} {params}");
    }
}

/// Timeline UI frame time with a 1000-clip / 20-track sequence: the real app under
/// `egui_kittest` (no window), per frame: app update (layout + painting), tessellation, and the
/// wgpu render of the frame when a GPU adapter exists.
/// Set FILMCRAFT_BENCH_EVERYDAY=1 for a 200-clip, 8-track 1080p edit.
pub fn timeline(o: &Opts) -> Vec<Value> {
    let dense = std::env::var("FILMCRAFT_BENCH_DENSE").as_deref() == Ok("1");
    let everyday = !dense && std::env::var("FILMCRAFT_BENCH_EVERYDAY").as_deref() == Ok("1");
    let Some(path) = fixture(if everyday { "a1080.mp4" } else { "clip360.mp4" }) else {
        eprintln!("timeline: skipped (fixture unavailable)");
        return Vec::new();
    };
    let gpu = o.gpu && Display::new(true).gpu_available();
    let frames = if o.quick { 40 } else { 120 };
    let mut rows = Vec::new();
    for _ in 0..o.repeat {
        let mut s = Session::default();
        let item = playback::import(&mut s, &path);
        let (_, clips) = timeline_sequence(&mut s, item, "Timeline", 7, everyday);
        // Export the identical generated project for native desktop checks.
        if let Ok(path) = std::env::var("FILMCRAFT_BENCH_SAVE_PROJECT") {
            assert!(!std::path::Path::new(&path).exists(), "choose a new benchmark output path");
            s.execute("file.saveAs", json!({"path": path})).expect("save generated timeline");
            return rows;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut b = egui_kittest::Harness::builder().with_size(egui::vec2(1920.0, 1080.0)).with_max_steps(100_000);
        if gpu {
            b = b.wgpu();
        }
        let harness = b.build_eframe(move |cc| {
            filmcraft_ui_egui::framework::install_headless(&cc.egui_ctx);
            let mut app = filmcraft_ui_egui::FilmcraftApp::new(s, &cc.egui_ctx).with_control(rx);
            if std::env::var_os("FILMCRAFT_BENCH_NO_TILES").is_some() {
                app.ui.timeline.show_thumbnails = false;
            }
            app
        });
        let mut ui = Ui { harness, tx };
        for _ in 0..8 {
            ui.frame();
        }
        ui.call("ui.set", json!({"timeline": {"videoTrackHeight": 34, "audioTrackHeight": 30}}));
        let mut views = vec![
            (
                if dense {
                    "fit: 10000 clips"
                } else if everyday {
                    "fit: all 200 clips"
                } else {
                    "fit: all 1000 clips"
                },
                json!({"timeline": {"fit": true}}),
            ),
            ("zoomed, scrolling", json!({"timeline": {"pps": 120.0, "scroll": 0.0}})),
        ];
        if dense {
            views.push(("zoomed, late scroll", json!({"timeline":{"pps":120.0,"scroll":800.0}})));
            views.push(("live zoom", json!({"timeline":{"pps":80.0,"scroll":0.0}})));
            views.push(("clip drag", json!({"timeline":{"pps":120.0,"scroll":0.0}})));
        }
        for (view, setup) in views {
            ui.call("ui.set", setup);
            // settle the zoom animation, let thumbnails and waveforms arrive
            let t_settle = Instant::now();
            while t_settle.elapsed() < Duration::from_millis(if o.quick { 800 } else { 2500 }) {
                ui.frame();
                std::thread::sleep(Duration::from_millis(5));
            }
            if std::env::var_os("FILMCRAFT_BENCH_WARM").is_some() && view.starts_with("fit:") {
                for _ in 0..8 {
                    let sample = ui.idle();
                    eprintln!("warming {sample}");
                    if sample["jobs"] == 0 && sample["queued"] == 0 {
                        break;
                    }
                }
            }
            let (mut upd, mut tess, mut rend, mut total) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let mut vertices = 0usize;
            let mut shapes = 0usize;
            let scrolling = view.starts_with("zoomed");
            let mut scroll = if view.ends_with("late scroll") { 800.0 } else { 0.0 };
            let mut visible = 0;
            let mut drag = None;
            let elements = ui.call("ui.elements", json!({"prefix":"timeline.clip."}));
            for element in elements["result"].as_array().expect("registered timeline elements") {
                let Some(id) = element["id"].as_str().and_then(|s| s.strip_prefix("timeline.clip.")).and_then(|s| s.parse::<u64>().ok()) else { continue };
                visible += 1;
                if view == "clip drag" && drag.is_none() {
                    let [x, y, w, h] = [0, 1, 2, 3].map(|i| element["rect"][i].as_f64().unwrap() as f32);
                    if w > 80.0 && h > 18.0 && x > 5.0 && x + w < 1800.0 && y > 100.0 && y + h < 1050.0 {
                        drag = Some((filmcraft_project::ClipId(id), egui::pos2(x + 0.4 * w, y + h * 0.4)));
                    }
                }
            }
            if view == "clip drag" {
                let (_, pos) = drag.expect("visible clip for pointer drag");
                ui.harness.hover_at(pos);
                ui.frame();
                ui.harness.input_mut().events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                });
                ui.frame();
            }
            for i in 0..frames {
                let x = 300.0 + (i as f32 * 13.0) % 1500.0;
                let pos = drag.map_or(egui::pos2(x, 820.0), |(_, p)| p + egui::vec2(12.0 + 100.0 * i as f32 / frames as f32, 0.0));
                ui.harness.hover_at(pos);
                let reply = if scrolling || view == "live zoom" {
                    scroll += 0.2;
                    let update = if scrolling { json!({"timeline":{"scroll":scroll}}) } else { json!({"timeline":{"pps":15.0+4.0*i as f64}}) };
                    let (request, reply) = filmcraft_ui_egui::control::ControlRequest::new("ui.set", update);
                    ui.tx.send(request).expect("control");
                    Some(reply)
                } else {
                    None
                };
                let t0 = Instant::now();
                ui.frame();
                let u = ms(t0.elapsed());
                if let Some(reply) = reply {
                    reply.try_recv().expect("scroll control reply");
                }
                let out = ui.harness.output();
                shapes = out.shapes.len();
                let t1 = Instant::now();
                let prims = ui.harness.ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                let te = ms(t1.elapsed());
                vertices = prims
                    .iter()
                    .map(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                        _ => 0,
                    })
                    .sum();
                let r = if gpu {
                    let t2 = Instant::now();
                    let _ = ui.harness.render();
                    Some(ms(t2.elapsed()))
                } else {
                    None
                };
                upd.push(u);
                tess.push(te);
                total.push(u + r.unwrap_or(te));
                if let Some(r) = r {
                    rend.push(r);
                }
            }
            if let Some((id, p)) = drag {
                ui.harness.input_mut().events.push(egui::Event::PointerButton {
                    pos: p + egui::vec2(112.0, 0.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                });
                ui.frame();
                eprintln!("dragged clip {}, selected={}", id.0, ui.harness.state().session.state.selection.contains(&id));
            }
            eprintln!("timeline {view}: update p50 {:.2} ms, p95 {:.2} ms", pct(&upd, 0.5), pct(&upd, 0.95));
            let idle = if std::env::var_os("FILMCRAFT_BENCH_IDLE").is_some() && view.starts_with("fit:") && !gpu { Some(ui.idle()) } else { None };
            rows.push(json!({
                "tiles":ui.harness.state().ui.timeline.show_thumbnails, "idle":idle, "input_hooks_per_step":1,
                "registered_clip_nodes": visible, "volume_keys":if dense {12000} else {0}, "view": view, "clips": clips, "frames": frames, "gpu": gpu,
                "update_p50_ms": pct(&upd, 0.5), "update_p95_ms": pct(&upd, 0.95),
                "tess_p50_ms": pct(&tess, 0.5), "tess_p95_ms": pct(&tess, 0.95),
                "render_p50_ms": pct(&rend, 0.5), "render_p95_ms": pct(&rend, 0.95),
                "total_p50_ms": pct(&total, 0.5), "total_p95_ms": pct(&total, 0.95),
                "shapes": shapes, "vertices": vertices, "load": load_avg(),
            }));
        }
    }
    rows
}

// ------------------------------------------------------------------------------------ export

/// Export throughput of a 1080p H.264 sequence (clip with AAC audio) to H.264 + AAC and ProRes.
pub fn export(o: &Opts) -> Vec<Value> {
    let Some(path) = fixture("a1080.mp4") else {
        eprintln!("export: skipped (fixture unavailable)");
        return Vec::new();
    };
    let secs = if o.quick { 3.0 } else { 8.0 };
    let dir = tempfile::Builder::new().prefix("filmcraft-bench-export-").tempdir().expect("tmp dir");
    let mut rows = Vec::new();
    // Scenes: (id, format, label, extension, effects-heavy). `--only` matches the id exactly here,
    // so `--only h264` runs the plain scene and `--only h264_fx` only the layered one.
    let scenes = [
        ("h264", "h264", "H.264 + AAC (MP4)", "mp4", false),
        ("h264_fx", "h264", "H.264 + AAC, 3 layers + effects", "mp4", true),
        ("prores", "prores", "ProRes 422 (MOV)", "mov", false),
    ];
    for (id, format, label, ext, fx) in scenes.into_iter().filter(|f| o.only.as_deref().is_none_or(|x| x == f.0)) {
        let mut runs = Vec::new();
        let mut cpu = Vec::new();
        let mut bytes = 0u64;
        let mut frames = 0i64;
        let hw0 = filmcraft_engine::export::hw_encode_stats();
        let gpu0 = filmcraft_engine::export::gpu_render_stats();
        let mut readbacks = Vec::new();
        // The engine's headless session does not register the app's GPU export renderer; the bench
        // does it here so `--gpu-rendering auto` measures the GPU path (and the row reports the
        // frames it actually rendered on the GPU).
        filmcraft_engine::export::register_frame_renderer(gpu_export_frame_renderer_factory);
        for _ in 0..o.repeat {
            let mut s = Session::default();
            let a = playback::import(&mut s, &path);
            let seq = if fx {
                // PiP layers: (scale %, position, rotation, opacity %); effects per layer, GPU-capable only
                let layers = [(a, 100.0, None, 0.0, 100.0), (a, 50.0, Some((480.0, -270.0)), 0.0, 100.0), (a, 33.0, Some((-560.0, 300.0)), 0.0, 70.0)];
                let per_layer: [&[&str]; 3] = [&["proc_amp", "gaussian_blur", "vignette"], &["brightness_contrast"], &["sharpen"]];
                playback::build_sequence_fx(&mut s, 1920, 1080, &layers, &per_layer, secs)
            } else {
                playback::build_sequence(&mut s, 1920, 1080, &[(a, 100.0, None, 0.0, 100.0)], &[], secs)
            };
            // build_sequence adds video only: add the clip's audio on A1 for the AAC encode
            s.edit("audio", |p, _| {
                let rate = FrameRate::FPS_23_976;
                let it = p
                    .make_track_item(a, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.snap(Tick::from_seconds_f64(secs))), rate)
                    .expect("audio item");
                p.sequence_mut(seq).expect("seq").audio_tracks[0].items.push(it);
                Ok(())
            })
            .expect("audio");
            frames = s.project.sequence(seq).map(|q| q.settings.frame_rate.frame_at(q.duration())).unwrap_or(0);
            let out = dir.path().join(format!("out.{ext}"));
            filmcraft_export::reset_export_lock_wait();
            filmcraft_gpu::export_renderer::timing::reset();
            let stages0 = filmcraft_export::stage_times();
            let (t0, c0) = (Instant::now(), cpu_now());
            // `--hw auto`: the hardware encoder too (NVENC H.264 on Windows); `--hw off`: ours
            let hardware = if o.hw == "off" { "off" } else { "auto" };
            let r = s.execute("file.exportMedia", json!({"path": out.to_string_lossy(), "format": format, "hardwareEncoding": hardware, "gpuRendering": if o.hw == "off" { "off" } else { "auto" }, "wait": true}));
            let dt = t0.elapsed().as_secs_f64();
            if let Err(e) = r {
                eprintln!("export {format}: {e}");
                break;
            }
            if let Some(e) = s.jobs.last().and_then(|j| j.progress.error.lock().ok().and_then(|g| g.clone())) {
                eprintln!("export {format}: {e}");
                break;
            }
            // where this export's wall time went (render overlaps encode + audio + mux; `wait` is the
            // encoding side waiting for the render)
            let stages: Vec<String> = filmcraft_export::stage_times()
                .iter()
                .zip(&stages0)
                .map(|((s, after), (_, before))| format!("{} {:.0}", s.name(), after.saturating_sub(*before) as f64 / 1e6))
                .collect();
            eprintln!("  [stages for {id}, ms] {}", stages.join(", "));
            let lock_wait = filmcraft_export::export_lock_wait();
            let gpu_timings = filmcraft_gpu::export_renderer::timing::get();
            // The benchmark resets export timings before each repeat. Keep
            // these samples in the same order as runs_s, including fallbacks.
            readbacks.push(
                filmcraft_gpu::export_renderer::timing::counters()
                    .into_iter()
                    .filter(|(k, _)| k.starts_with("readback") || k.starts_with("i420") || k.starts_with("nv12"))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            );
            if gpu_timings.frames > 0 {
                let f = gpu_timings.frames as f64;
                eprintln!(
                    "  [GPU timings for {id}] lock_wait: {:.1} ms ({:.2} ms/f), submit: {:.1} ms ({:.2} ms/f), map_wait: {:.1} ms ({:.2} ms/f), convert: {:.1} ms ({:.2} ms/f)",
                    lock_wait.as_secs_f64() * 1000.0,
                    lock_wait.as_secs_f64() * 1000.0 / f,
                    gpu_timings.submit.as_secs_f64() * 1000.0,
                    gpu_timings.submit.as_secs_f64() * 1000.0 / f,
                    gpu_timings.map_wait.as_secs_f64() * 1000.0,
                    gpu_timings.map_wait.as_secs_f64() * 1000.0 / f,
                    gpu_timings.convert.as_secs_f64() * 1000.0,
                    gpu_timings.convert.as_secs_f64() * 1000.0 / f,
                );
            }
            runs.push(dt);
            cpu.push(ms(cpu_now() - c0) / frames.max(1) as f64);
            bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        }
        if runs.is_empty() {
            continue;
        }
        let best = runs.iter().cloned().fold(f64::MAX, f64::min);
        eprintln!("export {id}: {frames} frames in {best:.1} s");
        rows.push(json!({
            "scene": id, "format": label, "frames": frames, "seconds": best, "fps": frames as f64 / best,
            "realtime": frames as f64 / best / FrameRate::FPS_23_976.as_f64(), "cpu_ms_per_frame": median(&cpu),
            "mbytes": bytes as f64 / 1e6, "runs_s": runs, "load": load_avg(),
            "gpu_readback_runs": readbacks,
            // pictures encoded by a hardware encoder during this row (zero with --hw off or where there is none)
            "hw_frames": filmcraft_engine::export::hw_encode_stats().frames.saturating_sub(hw0.frames),
            // frames composited by the GPU export renderer (zero with --gpu-rendering off or where there is no adapter)
            "gpu_frames": filmcraft_engine::export::gpu_render_stats().frames.saturating_sub(gpu0.frames),
            "gpu_fallbacks": filmcraft_engine::export::gpu_render_stats().fallbacks.saturating_sub(gpu0.fallbacks),
        }));
    }
    rows
}

// ------------------------------------------------------------------------------------ project

/// Save and open a large project: 5 sequences × 1000 clips (20 tracks each).
pub fn project(o: &Opts) -> Vec<Value> {
    let Some(path) = fixture("clip360.mp4") else {
        eprintln!("project: skipped (fixture unavailable)");
        return Vec::new();
    };
    let mut s = Session::default();
    let item = playback::import(&mut s, &path);
    let mut clips = 0;
    for k in 0..5 {
        clips += big_sequence(&mut s, item, &format!("Sequence {}", k + 1), 11 + k as u64).1;
    }
    let dir = tempfile::Builder::new().prefix("filmcraft-bench-project-").tempdir().expect("tmp dir");
    let file = dir.path().join("big.fcproj");
    let n = o.repeat.max(3);
    let (mut save, mut open) = (Vec::new(), Vec::new());
    for _ in 0..n {
        let t0 = Instant::now();
        s.execute("file.saveAs", json!({"path": file.to_string_lossy()})).expect("save");
        save.push(ms(t0.elapsed()));
        let mut s2 = Session::default();
        let t1 = Instant::now();
        s2.execute("file.open", json!({"path": file.to_string_lossy()})).expect("open");
        open.push(ms(t1.elapsed()));
        assert_eq!(s2.project.items.len(), s.project.items.len());
    }
    let mbytes = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) as f64 / 1e6;
    eprintln!("project: save {:.0} ms, open {:.0} ms ({clips} clips, {mbytes:.1} MB)", median(&save), median(&open));
    let row = |what: &str, v: &[f64]| json!({"what": what, "clips": clips, "mbytes": mbytes, "p50_ms": median(v), "min_ms": v.iter().cloned().fold(f64::MAX, f64::min), "runs_ms": v, "load": load_avg()});
    vec![row("save (file.saveAs)", &save), row("open (file.open)", &open)]
}
