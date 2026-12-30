//! Measures the macOS zero-copy capture pipeline on a real display and the connected camera.
//!
//! `cargo run --release -p filmcraft-platform --example capture_bench -- [--seconds 3] [--width 1920 --height 1080 --fps 30] [--codec h264|hevc] [--camera-device ID] [--matte off|blur] [--scenes 1080p30,1080p60,4K30] [--json]`
//!
//! For 1080p30, 1080p60 and 4K30 it composes a scene with the main display, the first connected
//! camera (when one is present), a translucent colour band and a cached RGBA title strip on the
//! Metal compositor, encodes it with VideoToolbox and prints achieved fps, dropped target slots and
//! per-stage work times.

use std::time::{Duration, Instant};

use filmcraft_platform::capture_gpu::{GpuCapturePipeline, GpuCodec, GpuEncodeConfig, GpuLayer, GpuScene, GpuSource, GpuTransform};
use filmcraft_platform::{camera_capture, screen_capture};

struct Stats {
    frames: u64,
    dropped: u64,
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    input_ms: f64,
    compose_ms: f64,
    preview_ms: f64,
    encode_ms: f64,
    packets: u64,
}

fn title_rgba(w: usize, h: usize) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let border = x < 4 || y < 4 || x + 4 >= w || y + 4 >= h;
            let bar = !border && (x / 10 + y / 10) % 5 == 0;
            if border || bar {
                let a = if border { 230u8 } else { 200u8 };
                let i = (y * w + x) * 4;
                px[i] = 255;
                px[i + 1] = 255;
                px[i + 2] = 255;
                px[i + 3] = a;
            }
        }
    }
    px
}

struct BenchSpec<'a> {
    name: &'a str,
    width: u32,
    height: u32,
    fps: u32,
    seconds: f64,
    display: &'a str,
    camera: Option<&'a str>,
    codec: GpuCodec,
}

fn bench(spec: &BenchSpec<'_>) -> Result<Stats, String> {
    let BenchSpec { name, width, height, fps, seconds, display, camera, codec } = *spec;
    screen_capture::set_stream_fps(fps);
    let mut pipeline = GpuCapturePipeline::new(GpuEncodeConfig { width, height, fps, codec, bitrate_kbps: 12_000 })?;
    let title = title_rgba(640, 96);
    let mut layers = vec![GpuLayer {
        visible: true,
        source: GpuSource::Screen { source: display, region: None },
        transform: GpuTransform { x: 0.5, y: 0.5, width: 1.0, height: 1.0, rotation: 0.0 },
        opacity: 1.0,
    }];
    if let Some(camera) = camera {
        layers.push(GpuLayer {
            visible: true,
            source: GpuSource::Camera { device: camera },
            transform: GpuTransform { x: 0.82, y: 0.2, width: 0.26, height: 0.26, rotation: 0.0 },
            opacity: 1.0,
        });
    }
    layers.push(GpuLayer {
        visible: true,
        source: GpuSource::Color { rgba: [20, 60, 120, 160] },
        transform: GpuTransform { x: 0.5, y: 0.93, width: 1.0, height: 0.12, rotation: 0.0 },
        opacity: 0.8,
    });
    layers.push(GpuLayer {
        visible: true,
        source: GpuSource::Rgba { rgba: &title, width: 640, height: 96, key: 7 },
        transform: GpuTransform { x: 0.5, y: 0.93, width: 0.45, height: 0.1, rotation: 0.0 },
        opacity: 1.0,
    });
    let scene = GpuScene { background: [8, 10, 14, 255], layers: &layers };
    // Warm up source streams, the text texture upload and the encoder session.
    for i in 0..8 {
        pipeline.encode(&scene, i, true)?;
    }
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    let target = (seconds * f64::from(fps)).round().max(1.0) as u64;
    let start = Instant::now();
    let mut next = start;
    let mut frames = 0u64;
    let mut dropped = 0u64;
    let mut packets = 0u64;
    let mut times = Vec::with_capacity(target as usize);
    let mut stages = [0.0f64; 4];
    for _ in 0..target {
        while Instant::now() < next {
            std::thread::sleep(Duration::from_millis(1));
        }
        let now = Instant::now();
        if next <= now {
            let late = now.duration_since(next);
            let skipped = (late.as_secs_f64() / interval.as_secs_f64().max(1e-9)).floor() as u64;
            dropped += skipped;
            next = now + interval;
        } else {
            next += interval;
        }
        let frame_start = Instant::now();
        let want_preview = frames == 0 || frames.is_multiple_of(8);
        let out = pipeline.encode(&scene, frames + 8, want_preview)?;
        let timings = pipeline.last_timings();
        stages[0] += timings.input_ms;
        stages[1] += timings.compose_ms;
        stages[2] += timings.preview_ms;
        stages[3] += timings.encode_ms;
        times.push(frame_start.elapsed().as_secs_f64() * 1000.0);
        packets += out.packets.len() as u64;
        frames += 1;
    }
    let flushed = pipeline.flush()?;
    packets += flushed.len() as u64;
    let elapsed = start.elapsed().as_secs_f64();
    times.sort_by(|a, b| a.total_cmp(b));
    let sum: f64 = times.iter().sum();
    let n = times.len().max(1) as f64;
    let p = |q: f64| times[((times.len().saturating_sub(1)) as f64 * q).round() as usize];
    let stats = Stats {
        frames,
        dropped,
        mean_ms: sum / n,
        p50_ms: p(0.5),
        p95_ms: p(0.95),
        max_ms: *times.last().unwrap_or(&0.0),
        input_ms: stages[0] / n,
        compose_ms: stages[1] / n,
        preview_ms: stages[2] / n,
        encode_ms: stages[3] / n,
        packets,
    };
    println!(
        "{name:<10} {width}x{height}@{fps}: frames {} in {elapsed:.2}s ({:.1} fps), dropped {}, work mean {:.2} ms, p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms, packets {}",
        stats.frames,
        stats.frames as f64 / elapsed.max(1e-6),
        stats.dropped,
        stats.mean_ms,
        stats.p50_ms,
        stats.p95_ms,
        stats.max_ms,
        stats.packets
    );
    println!(
        "           stages mean: input {:.2} ms, GPU compose {:.2} ms, preview {:.2} ms, VideoToolbox submit {:.2} ms",
        stats.input_ms, stats.compose_ms, stats.preview_ms, stats.encode_ms
    );
    Ok(stats)
}

fn main() {
    let mut seconds = 3.0f64;
    let mut width_opt: Option<u32> = None;
    let mut height_opt: Option<u32> = None;
    let mut fps_opt: Option<u32> = None;
    let mut codec = GpuCodec::H264;
    let mut camera_device: Option<String> = None;
    let mut matte = "off".to_string();
    let mut scene_list: Option<Vec<String>> = None;
    let mut json = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--seconds" => {
                seconds = args.next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(3.0).clamp(0.5, 30.0);
            }
            "--width" => width_opt = args.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (16..=3840).contains(v)),
            "--height" => height_opt = args.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (16..=2160).contains(v)),
            "--fps" => fps_opt = args.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (1..=60).contains(v)),
            "--codec" => {
                codec = match args.next().as_deref() {
                    Some("h264") => GpuCodec::H264,
                    Some("hevc") => GpuCodec::Hevc,
                    other => {
                        eprintln!("unknown codec `{}` (use h264 or hevc)", other.unwrap_or(""));
                        std::process::exit(2);
                    }
                };
            }
            "--camera-device" => camera_device = args.next(),
            "--matte" => {
                matte = args.next().unwrap_or_default();
                if !matches!(matte.as_str(), "off" | "blur") {
                    eprintln!("unknown matte mode `{matte}` (use off or blur)");
                    std::process::exit(2);
                }
            }
            "--scenes" => {
                let value = args.next().unwrap_or_default();
                scene_list = Some(value.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
            }
            "--json" => json = true,
            "--help" | "-h" => {
                println!(
                    "usage: capture_bench [--seconds N] [--width W --height H --fps F] [--codec h264|hevc] [--camera-device ID] [--matte off|blur] [--scenes 1080p30,1080p60,4K30] [--json]"
                );
                return;
            }
            other => {
                eprintln!("unknown option `{other}`");
                std::process::exit(2);
            }
        }
    }
    if !filmcraft_platform::capture_gpu::metal_available() {
        eprintln!("no Metal device on this machine");
        std::process::exit(1);
    }
    let Some(display) = screen_capture::main_screen_info().map(|s| format!("screen:{}", s.display_id)) else {
        eprintln!("no display to capture");
        std::process::exit(1);
    };
    let cameras = camera_capture::cameras();
    if json {
        eprintln!("available cameras: {}", cameras.iter().map(|c| format!("{} ({})", c.name, c.id)).collect::<Vec<_>>().join(", "));
    } else if cameras.is_empty() {
        println!("available cameras: none");
    } else {
        let list: Vec<String> = cameras.iter().map(|c| format!("{} ({})", c.name, c.id)).collect();
        println!("available cameras: {}", list.join(", "));
    }
    let camera = match camera_device.as_deref() {
        Some("none") => None,
        Some(id) => match cameras.iter().find(|c| c.id == id || c.name.eq_ignore_ascii_case(id)) {
            Some(cam) => Some(cam),
            None => {
                eprintln!(
                    "no camera device `{id}` (available: {})",
                    if cameras.is_empty() { "none".into() } else { cameras.iter().map(|c| c.id.clone()).collect::<Vec<_>>().join(", ") }
                );
                std::process::exit(2);
            }
        },
        None => cameras.first(),
    };
    let mut matte_state = "off";
    if matte == "blur" {
        matte_state = "unavailable";
        match filmcraft_platform::camera_matte::availability() {
            Ok(()) => {
                eprintln!("WARNING: the capture bench does not run the Vision segmentation pass yet; matte cost is not measured");
            }
            Err(reason) => eprintln!("WARNING: matte blur unavailable ({reason}); measuring without a matte"),
        }
    }
    match camera {
        Some(camera) => {
            if !json {
                println!("real capture: display {display}, camera {} ({})", camera.name, camera.id);
            }
        }
        None => eprintln!("WARNING: no camera device selected or detected; benchmarking the real display without the camera layer"),
    }
    let camera_id = camera.map(|c| c.id.as_str());
    let mut profiles: Vec<(String, u32, u32, u32)> = if width_opt.is_some() || height_opt.is_some() || fps_opt.is_some() {
        vec![("custom".into(), width_opt.unwrap_or(1920), height_opt.unwrap_or(1080), fps_opt.unwrap_or(30))]
    } else {
        vec![("1080p30".into(), 1920, 1080, 30), ("1080p60".into(), 1920, 1080, 60), ("4K30".into(), 3840, 2160, 30)]
    };
    if let Some(names) = &scene_list {
        let known = profiles.clone();
        let mut chosen = Vec::new();
        for name in names {
            if let Some(p) = known.iter().find(|p| p.0.eq_ignore_ascii_case(name)) {
                chosen.push(p.clone());
            } else {
                eprintln!("unknown scene profile `{name}` (available: {})", known.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "));
                std::process::exit(2);
            }
        }
        profiles = chosen;
    }
    let mut failed = false;
    let mut results = Vec::new();
    for (name, w, h, fps) in &profiles {
        match bench(&BenchSpec { name, width: *w, height: *h, fps: *fps, seconds, display: &display, camera: camera_id, codec }) {
            Ok(stats) => {
                results.push(format!(
                    "{{\"profile\":\"{name}\",\"width\":{w},\"height\":{h},\"fps\":{fps},\"seconds\":{seconds:.2},\"frames\":{},\"dropped\":{},\"meanMs\":{:.3},\"p50Ms\":{:.3},\"p95Ms\":{:.3},\"maxMs\":{:.3},\"inputMs\":{:.3},\"composeMs\":{:.3},\"previewMs\":{:.3},\"encodeMs\":{:.3},\"packets\":{},\"camera\":\"{}\",\"codec\":\"{}\",\"matte\":\"{}\"}}",
                    stats.frames,
                    stats.dropped,
                    stats.mean_ms,
                    stats.p50_ms,
                    stats.p95_ms,
                    stats.max_ms,
                    stats.input_ms,
                    stats.compose_ms,
                    stats.preview_ms,
                    stats.encode_ms,
                    stats.packets,
                    camera_id.unwrap_or("none"),
                    if codec == GpuCodec::Hevc { "hevc" } else { "h264" },
                    matte_state
                ));
            }
            Err(why) => {
                eprintln!("{name} failed: {why}");
                failed = true;
            }
        }
    }
    if json {
        println!("[{}]", results.join(","));
    }
    if failed {
        std::process::exit(1);
    }
}
