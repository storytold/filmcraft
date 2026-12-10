//! Warp Stabilizer analysis inside an export: how long the analysis holds up the first exported
//! frame, and how long a Cancel takes to stop the job while it is analysing.
//!
//! ```text
//! cargo run --release -p filmcraft-engine --example bench_stabilizer -- [--source clip.mov] [--secs S] [--cancel-after S]
//! ```
//!
//! Without `--source` the clip is a procedural demo scene (`--secs` long, 1080p) written once to
//! `target/fixtures/stabilizer-bench/` by FilmCraft's own encoders. Prints the wall time of an
//! export of the first frame only (almost all of it the analysis), then starts a full export,
//! sets Cancel after `--cancel-after` seconds and prints how long the job took to finish.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use filmcraft_engine::Session;
use filmcraft_export::{ExportSettings, Format};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource, SharedSource};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::{Value, json};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn generated_fixture(secs: u32) -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures/stabilizer-bench");
    let path = dir.join(format!("citynight1080_{secs}s.mp4"));
    if path.exists() {
        return Some(path);
    }
    std::fs::create_dir_all(&dir).ok()?;
    let tmp = dir.join(format!(".tmp{}.mp4", std::process::id()));
    let (w, h, rate) = (1920, 1080, FrameRate::FPS_30);
    let dur = rate.tick_of(rate.frame_at(Tick::from_seconds_f64(f64::from(secs))));
    let scene = Generator::Demo(DemoScene::CityNight);
    let src = GeneratorSource::new(scene.clone(), w, h, rate, dur);
    let mut p = Project::new("fixture");
    let clip = MediaClip {
        media: MediaRef::Generator(scene),
        info: src.info().clone(),
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        identity: None,
    };
    let item = p.add_item("scene", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, dur), rate)?;
    p.sequence_mut(seq)?.video_tracks[0].items.push(v);
    let settings = ExportSettings { format: Format::H264, path: tmp.to_string_lossy().into_owned(), bitrate_kbps: 20_000, ..Default::default() };
    let shared: SharedSource = Arc::new(src);
    let provider = move |id: ItemId| (id == item).then(|| shared.clone());
    eprintln!("generating {}", path.display());
    filmcraft_export::export(&Arc::new(p), seq, &settings, &provider, &Default::default()).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    Some(path)
}

/// A session with `src` on V1 of a sequence of its size, Warp Stabilizer applied.
fn session(src: &Path) -> Session {
    let mut s = Session::default();
    let r = s.execute("file.import", json!({ "paths": [src.to_string_lossy()] })).expect("import");
    let item = ItemId(r["items"].as_array().and_then(|a| a.first()).and_then(Value::as_u64).expect("imported item"));
    let info = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.info.clone()).expect("media");
    let v = info.video.clone().expect("video stream");
    let rate = v.frame_rate;
    let mut clip = None;
    s.edit("bench", |p, st| {
        let settings = SequenceSettings { width: v.width, height: v.height, frame_rate: rate, ..SequenceSettings::default() };
        let seq = p.new_sequence("Bench", settings, 1, 1, None);
        let d = p.item(item).map(|i| i.duration()).unwrap_or(Tick::ZERO);
        let mut vi = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, d), rate).expect("video item");
        for e in &mut vi.effects {
            filmcraft_project::resolve_auto_points(e, (v.width, v.height), (v.width, v.height));
        }
        clip = Some(vi.id);
        p.sequence_mut(seq).expect("sequence").video_tracks[0].items.push(vi);
        st.active_sequence = Some(seq);
        st.open_sequences = vec![seq];
        Ok(())
    })
    .expect("sequence");
    let clip = clip.expect("clip");
    s.execute("effects.apply", json!({"clips": [clip.0], "effect": "warp_stabilizer"})).expect("apply Warp Stabilizer");
    s
}

fn export_params(out: &Path, end: Option<f64>) -> Value {
    let mut p = json!({"path": out.to_string_lossy(), "format": "h264", "hardwareEncoding": "off", "gpuRendering": "off", "audio": false});
    if let Some(end) = end {
        p["range"] = json!("custom");
        p["startSeconds"] = json!(0.0);
        p["endSeconds"] = json!(end);
    }
    p
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let secs: u32 = arg(&args, "--secs").and_then(|v| v.parse().ok()).unwrap_or(10).max(1);
    let cancel_after: f64 = arg(&args, "--cancel-after").and_then(|v| v.parse().ok()).unwrap_or(2.0);
    let src = match arg(&args, "--source") {
        Some(p) => PathBuf::from(p),
        None => generated_fixture(secs).expect("could not write the source fixture (or pass --source)"),
    };
    let dir = std::env::temp_dir().join(format!("filmcraft-bench-stabilizer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("out.mp4");

    // 1. analysis: export the first frame only, from a cold cache
    filmcraft_render::vfx::clear_stabilizer_cache();
    let mut s = session(&src);
    let (t0, g0) = (Instant::now(), filmcraft_codecs::gop_stats());
    let mut p = export_params(&out, Some(0.02));
    p["wait"] = json!(true);
    s.execute("file.exportMedia", p).expect("export");
    if let Some(e) = s.jobs.last().and_then(|j| j.progress.error.lock().ok().and_then(|g| g.clone())) {
        panic!("export: {e}");
    }
    let g = filmcraft_codecs::gop_stats();
    println!(
        "first-frame export (cold analysis): {:.3} s; decoder: {} samples decoded, {} seeks, {} requests, {:.1} ms a sample",
        t0.elapsed().as_secs_f64(),
        g.decoded - g0.decoded,
        g.seeks - g0.seeks,
        (g.hits + g.misses) - (g0.hits + g0.misses),
        (g.decode_ns - g0.decode_ns) as f64 / 1e6 / (g.decoded - g0.decoded).max(1) as f64
    );
    let t0 = Instant::now();
    let mut p = export_params(&out, Some(0.02));
    p["wait"] = json!(true);
    s.execute("file.exportMedia", p).expect("export");
    println!("first-frame export (analysis cached): {:.3} s", t0.elapsed().as_secs_f64());

    // 2. cancel while analysing
    filmcraft_render::vfx::clear_stabilizer_cache();
    let mut s = session(&src);
    s.execute("file.exportMedia", export_params(&out, None)).expect("export");
    let job = s.jobs.last().cloned().expect("job");
    std::thread::sleep(Duration::from_secs_f64(cancel_after));
    let status = job.progress.status.lock().map(|g| g.clone()).unwrap_or_default();
    let done = job.progress.done.load(Ordering::Relaxed);
    let t0 = Instant::now();
    job.progress.cancel.store(true, Ordering::Relaxed);
    while !job.progress.finished.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(600) {
        std::thread::sleep(Duration::from_millis(2));
    }
    println!("cancel after {cancel_after:.1} s (status {status:?}, {done} frames done): job finished {:.3} s after Cancel", t0.elapsed().as_secs_f64());
    let _ = std::fs::remove_dir_all(&dir);
}
