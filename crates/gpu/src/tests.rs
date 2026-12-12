use super::blend_tests::device;
use super::*;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_render::Blend;
use filmcraft_render::plan::execute_cpu;

/// The largest per-channel difference of two pixel buffers: infinite when their lengths differ or
/// any difference is not finite (`f32::max` would skip a NaN), so a tolerance check fails on it.
fn max_px_diff(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return f32::INFINITY;
    }
    let mut max = 0.0f32;
    for (x, y) in a.iter().zip(b) {
        let d = (x - y).abs();
        if !d.is_finite() {
            return f32::INFINITY;
        }
        max = max.max(d);
    }
    max
}

#[test]
fn yuv_code_range_uniforms() {
    let mut mismatches = Vec::new();
    for bits in [8, 10, 12, 16] {
        let levels = (1u32 << bits) as f32;
        for range in [Range::Full, Range::Limited] {
            let src = SrcInfo {
                kind: 2,
                code_scale: if bits == 8 { 255.0 } else { levels },
                code_levels: levels,
                alpha: 0.0,
                chroma: (1, 1),
                size: (1, 1),
                color: filmcraft_color::ColorInfo { range, ..filmcraft_color::ColorInfo::REC709 },
                input: None,
            };
            let u = GpuCompositor::uniforms(&src, &Affine::IDENTITY, 1.0, Blend::Normal, (1, 1));
            // Full: 0..2^bits-1, neutral 2^(bits-1). Limited: BT.709 8-bit codes * 2^(bits-8).
            let expected = match range {
                Range::Full => [0.0, levels - 1.0, levels / 2.0, levels - 1.0],
                Range::Limited => [16.0, 219.0, 128.0, 224.0].map(|v| v * (1u32 << (bits - 8)) as f32),
            };
            if u[16..20] != expected {
                mismatches.push(format!("{bits}-bit {range:?}: {:?} != {expected:?}", &u[16..20]));
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// 10-bit 4:2:0 with an alpha plane uploads as its codes (`R16Unorm`) where the device has 16-bit
/// normalized textures, with the same picture as the half-float upload and the CPU; plans
/// prepared for such a compositor leave those planes unconverted.
#[test]
fn raw_16bit_planes_match_half_floats() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut raw = GpuCompositor::new(&dev, &q);
    if !raw.uploads_raw_16bit() {
        eprintln!("no 16-bit normalized textures on this adapter; skipping");
        return;
    }
    let (w, h) = (64u32, 16u32);
    let (cw, ch) = (w / 2, h / 2);
    let y: Vec<u16> = (0..w * h).map(|i| (64 + (i % w) * 876 / w) as u16).collect();
    // (gentle chroma ramps: the shader's bilinear chroma vs the CPU's differ on steep ones)
    let u: Vec<u16> = (0..cw * ch).map(|i| (448 + (i / cw) * 64 / ch) as u16).collect();
    let v: Vec<u16> = (0..cw * ch).map(|i| (600 - (i % cw) * 64 / cw) as u16).collect();
    let a: Vec<u16> = (0..w * h).map(|i| ((i / w) * 1023 / (h - 1)) as u16).collect();
    let frame = Arc::new(VideoFrame {
        width: w,
        height: h,
        data: PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, bits: 10, alpha: Some(Arc::new(a)) },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Default::default(),
    });
    let plan = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
    let skipped = prepare_with(&plan, true);
    assert!(skipped.layers.iter().all(Option::is_none), "raw 16-bit planes are not converted");
    raw.composite_prepared(&plan, Some(&skipped));
    let (_, _, raw_px) = raw.read_output().expect("raw readback");
    let mut half = GpuCompositor::new(&dev, &q);
    half.composite_prepared(&plan, Some(&prepare(&plan)));
    let (_, _, half_px) = half.read_output().expect("half-float readback");
    let cpu = execute_cpu(&plan).over_black_rgba8();
    let max = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
    assert!(max(&raw_px, &half_px) <= 1, "raw vs half floats: {}", max(&raw_px, &half_px));
    let (p99, mean, _) = super::blend_tests::stats8(&cpu, &raw_px, &vec![true; (w * h) as usize]);
    assert!(p99 <= 6 && mean < 1.5, "raw vs CPU: p99 {p99}, mean {mean}");
}

#[test]
fn yuv_code_range_gpu_matches_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let mut prepared_compositor = GpuCompositor::new(&dev, &q);
    for bits in [8, 10, 12, 16] {
        let scale = 1u32 << (bits - 8);
        for range in [Range::Full, Range::Limited] {
            // Constant chroma isolates range normalization from CPU/GPU chroma reconstruction.
            for (u, v) in [(128, 128), (64, 192), (192, 64)] {
                let y = (0..=255).map(|code| (code * scale) as u16).collect::<Vec<_>>();
                let planes = [Arc::new(y), Arc::new(vec![(u * scale) as u16; 256]), Arc::new(vec![(v * scale) as u16; 256])];
                let data = if bits == 8 {
                    PixelData::Yuv8 { planes: planes.map(|p| Arc::new(p.iter().map(|v| *v as u8).collect())), chroma: Chroma::C444, alpha: None }
                } else {
                    PixelData::Yuv16 { planes, chroma: Chroma::C444, bits, alpha: None }
                };
                let frame = Arc::new(VideoFrame {
                    width: 256,
                    height: 1,
                    data,
                    color: filmcraft_color::ColorInfo { range, ..filmcraft_color::ColorInfo::REC709 },
                    par: (1, 1),
                    pts: Default::default(),
                });
                let cpu = frame.to_rgba8();
                let plan = FramePlan::Layers { width: 256, height: 1, layers: vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
                c.composite(&plan);
                let (w, h, gpu) = c.read_output().expect("readback");
                assert_eq!((w, h, gpu.len()), (256, 1, cpu.len()));
                let error = cpu.iter().zip(&gpu).map(|(a, b)| a.abs_diff(*b)).max().expect("pixels");
                // One output-code tolerance: CPU f32 vs GPU f16 accumulator quantization.
                assert!(error <= 1, "{bits}-bit {range:?} U={u} V={v}: max error {error}");
                if u == 128 && v == 128 {
                    assert!(gpu.as_chunks::<4>().0.iter().all(|p| p[0] == p[1] && p[1] == p[2]), "neutral tint: {bits}-bit {range:?}");
                }
                let prepared = prepare(&plan);
                prepared_compositor.composite_prepared(&plan, Some(&prepared));
                assert_eq!(prepared_compositor.read_output().expect("prepared readback").2, gpu, "prepared: {bits}-bit {range:?}");
                eprintln!("range gate: {bits}-bit {range:?} U={u} V={v}, max error={error}, prepared=inline");
            }
        }
    }
}

fn yuv_frame(w: u32, h: u32) -> Arc<VideoFrame> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let y: Vec<u8> = (0..w * h).map(|i| (16 + ((i % w) * 219 / w)) as u8).collect();
    let u: Vec<u8> = (0..cw * ch).map(|i| (64 + (i / cw) * 128 / ch) as u8).collect();
    let v: Vec<u8> = (0..cw * ch).map(|i| (200 - (i % cw) * 100 / cw) as u8).collect();
    Arc::new(VideoFrame {
        width: w,
        height: h,
        data: PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma: Chroma::C420, alpha: None },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Default::default(),
    })
}

#[test]
fn gpu_matches_cpu_plan() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let pixels = filmcraft_media::generators::render(
        &filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::OceanSunset),
        320,
        180,
        1.0,
        24,
        filmcraft_time::FrameRate::FPS_24,
    )
    .unwrap();
    let rgba = Arc::new(VideoFrame::rgba8(320, 180, pixels));
    let (w, h) = (320usize, 180usize);
    let plan = FramePlan::Layers {
        width: w,
        height: h,
        layers: vec![
            PlanLayer { frame: yuv_frame(640, 360), matrix: Affine::scale(0.5, 0.5), opacity: 1.0, blend: Blend::Normal, fx: None, input: None },
            PlanLayer {
                frame: rgba,
                matrix: Affine::motion(Vec2::new(200.0, 100.0), Vec2::new(0.4, 0.4), 12.0, Vec2::new(160.0, 90.0)),
                opacity: 0.7,
                blend: Blend::Normal,
                fx: None,
                input: None,
            },
        ],
    };
    let cpu = execute_cpu(&plan).over_black_rgba8();
    c.composite(&plan);
    let (gw, gh, gpu) = c.read_output().expect("readback");
    assert_eq!((gw as usize, gh as usize), (w, h));
    // compare away from antialiased edges: mean abs error and 99th percentile
    let mut diffs: Vec<u32> =
        cpu.chunks(4).zip(gpu.chunks(4)).map(|(a, b)| (0..3).map(|k| (a[k] as i32 - b[k] as i32).unsigned_abs()).max().unwrap_or(0)).collect();
    diffs.sort_unstable();
    let p99 = diffs[diffs.len() * 99 / 100];
    let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
    assert!(p99 <= 6 && mean < 1.5, "p99 {p99}, mean {mean}");
    // cache: compositing the same plan again uploads nothing
    let before = c.uploaded_bytes;
    c.composite(&plan);
    assert_eq!(c.uploaded_bytes, before);
}

#[test]
fn half_float_conversion() {
    for v in [0.0f32, 1.0, 0.5, 0.123, 65504.0, -2.0, 1e-5] {
        let h = f32_to_f16(v);
        // decode
        let s = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
        let e = ((h >> 10) & 0x1f) as i32;
        let m = (h & 0x3ff) as f32;
        let d = if e == 0 { s * m * 2f32.powi(-24) } else { s * (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
        assert!((d - v).abs() <= v.abs() * 1e-3 + 1e-6, "{v} → {d}");
    }
}

#[test]
fn gpu_push_matches_cpu_with_alpha_and_surrounding_blends() {
    use filmcraft_project::ParamValue;
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let (w, h) = (128usize, 72usize);
    let layer = |side: usize| {
        let px = (0..w * h)
            .flat_map(|i| {
                let u = (i % w % 2) as f32;
                let v = (i / w % 2) as f32;
                let a = if side == 0 { (u + v) / 2.0 } else { 1.0 - (u + v) / 2.0 };
                [u * a, v * a, 0.5 * a, a]
            })
            .collect();
        PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w as u32, h as u32, px)), Affine::IDENTITY, 0.7, Blend::Normal)
    };
    let mut worst = (0, 0.0f64);
    for direction in 0..4 {
        for blur in [0.0, 50.0, 100.0] {
            for progress in [0.0, 0.25, 0.37, 0.5, 0.75, 1.0] {
                let mut effect = filmcraft_project::find_effect("push").unwrap().instance();
                effect.param_mut("direction").unwrap().value = ParamValue::Choice(direction);
                effect.param_mut("motion_blur").unwrap().value = ParamValue::Float(blur);
                let mut above = layer(1);
                above.blend = Blend::Multiply;
                let plan = FramePlan::Composite {
                    width: w,
                    height: h,
                    steps: vec![
                        PlanStep::Layers(vec![layer(1)]),
                        PlanStep::Transition { inputs: [vec![layer(0)], vec![layer(1)]], effect, progress, scale: 1.0, blend: Blend::Normal },
                        PlanStep::Layers(vec![above]),
                    ],
                };
                let cpu = execute_cpu(&plan).over_black_rgba8();
                c.composite_prepared(&plan, Some(&prepare(&plan)));
                let (_, _, gpu) = c.read_output().expect("readback");
                let mut diffs: Vec<u32> =
                    cpu.as_chunks::<4>().0.iter().zip(gpu.as_chunks::<4>().0).map(|(a, b)| (0..3).map(|k| a[k].abs_diff(b[k]) as u32).max().unwrap()).collect();
                diffs.sort_unstable();
                let p99 = diffs[diffs.len() * 99 / 100];
                let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
                worst = (worst.0.max(p99), worst.1.max(mean));
                // Existing compositor acceptance band; moving edges included.
                assert!(p99 <= 6 && mean < 1.5, "direction {direction}, blur {blur}, progress {progress}: p99 {p99}, mean {mean}");
            }
        }
    }
    assert_eq!(c.gpu_transitions, 4 * 3 * 6);
    assert_eq!(c.cpu_transitions, 0);
    eprintln!("Push 72 cases: worst p99 {}, mean {}", worst.0, worst.1);
    let fallback = FramePlan::Composite {
        width: w,
        height: h,
        steps: vec![PlanStep::Transition {
            inputs: [vec![layer(0)], vec![layer(1)]],
            effect: filmcraft_project::find_effect("cross_dissolve").unwrap().instance(),
            progress: 0.37,
            scale: 1.0,
            blend: Blend::Normal,
        }],
    };
    c.composite(&fallback);
    let (_, _, got) = c.read_output().expect("fallback readback");
    let expected = execute_cpu(&fallback).over_black_rgba8();
    assert!(got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1));
    assert_eq!(c.cpu_transitions, 1);
    assert_eq!(c.gpu_transitions, 4 * 3 * 6);

    // Reuse both input targets across ordered transitions; preparation advances past intervening layers.
    let transition = |progress| PlanStep::Transition {
        inputs: [vec![layer(0)], vec![layer(1)]],
        effect: filmcraft_project::find_effect("push").unwrap().instance(),
        progress,
        scale: 1.0,
        blend: Blend::Normal,
    };
    let mut middle = layer(0);
    middle.blend = Blend::Screen;
    let stacked = FramePlan::Composite {
        width: w,
        height: h,
        steps: vec![PlanStep::Layers(vec![layer(1)]), transition(0.25), PlanStep::Layers(vec![middle]), transition(0.75)],
    };
    c.composite_prepared(&stacked, Some(&prepare(&stacked)));
    let (_, _, gpu) = c.read_output().expect("stacked readback");
    let cpu = execute_cpu(&stacked).over_black_rgba8();
    // One byte level tolerates half-float resolve rounding.
    assert!(gpu.iter().zip(cpu).all(|(a, b)| a.abs_diff(b) <= 1), "stacked transitions exceed one byte level");
    assert_eq!(c.gpu_transitions, 4 * 3 * 6 + 2);
    assert_eq!(c.cpu_transitions, 1);
}

#[test]
fn gpu_free_edge_transition_keeps_the_clip_blend_mode() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let (w, h) = (128usize, 72usize);
    // Opaque patterns (not white) so a Multiply composite of the transition result is a different
    // picture from drawing it over Normal.
    let pattern = |upper: bool| -> Vec<f32> {
        (0..w * h)
            .flat_map(|i| {
                let (u, v) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                let c = if upper { [0.9 - 0.5 * v, 0.7 - 0.4 * u, 0.5 + 0.4 * u] } else { [0.2 + 0.6 * u, 0.3 + 0.5 * v, 0.4] };
                [c[0], c[1], c[2], 1.0]
            })
            .collect()
    };
    let layer = |px: Vec<f32>| PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w as u32, h as u32, px)), Affine::IDENTITY, 1.0, Blend::Normal);
    let lower = pattern(false);
    let upper = pattern(true);
    // A transition from nothing on a Multiply clip above a visible lower track.
    let plan = |blend: Blend, progress: f32| FramePlan::Composite {
        width: w,
        height: h,
        steps: vec![
            PlanStep::Layers(vec![layer(lower.clone())]),
            PlanStep::Transition {
                inputs: [vec![layer(upper.clone())], Vec::new()],
                effect: filmcraft_project::find_effect("lens_blur").unwrap().instance(),
                progress,
                scale: 1.0,
                blend,
            },
        ],
    };
    let mut worst_mode_diff = 0u8;
    for progress in [0.1, 0.5, 0.9] {
        let multiply = plan(Blend::Multiply, progress);
        let cpu = execute_cpu(&multiply).over_black_rgba8();
        let (gpu_before, cpu_before) = (c.gpu_transitions, c.cpu_transitions);
        c.composite_prepared(&multiply, Some(&prepare(&multiply)));
        assert_eq!(c.gpu_transitions, gpu_before + 1, "progress {progress}: drawn on the GPU");
        assert_eq!(c.cpu_transitions, cpu_before, "progress {progress}: nothing fell back");
        let (_, _, gpu) = c.read_output().expect("readback");
        let mut diffs: Vec<u32> =
            cpu.as_chunks::<4>().0.iter().zip(gpu.as_chunks::<4>().0).map(|(a, b)| (0..3).map(|k| a[k].abs_diff(b[k]) as u32).max().unwrap()).collect();
        diffs.sort_unstable();
        let p99 = diffs[diffs.len() * 99 / 100];
        let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
        // Existing compositor acceptance band.
        assert!(p99 <= 6 && mean < 1.5, "progress {progress}: p99 {p99}, mean {mean}");
        // The mode reaches the composite: drawing the same result Normal is a different picture
        // (as far as the transition result is opaque at this progress).
        let normal = execute_cpu(&plan(Blend::Normal, progress)).over_black_rgba8();
        let mode_diff = cpu.iter().zip(&normal).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        eprintln!("progress {progress}: p99 {p99}, mean {mean}, Multiply vs Normal max {mode_diff}");
        worst_mode_diff = worst_mode_diff.max(mode_diff);
    }
    assert!(worst_mode_diff > 2, "Multiply looks like Normal: {worst_mode_diff}");
    // the isolated result texture is held only while frames use it
    assert!(c.transition_result.is_some(), "the Multiply result was drawn into its own texture");
    let plain = FramePlan::Composite { width: w, height: h, steps: vec![PlanStep::Layers(vec![layer(lower.clone())])] };
    c.composite_prepared(&plain, Some(&prepare(&plain)));
    assert!(c.transition_result.is_none(), "a frame without such a transition releases the result texture");
}

#[test]
fn prepared_upload_matches_inline_conversion() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (w, h) = (64u32, 36u32);
    let yuv16 = Arc::new(VideoFrame {
        width: w,
        height: h,
        data: PixelData::Yuv16 {
            planes: [
                Arc::new((0..w * h).map(|i| (64 + (i * 7) % 876) as u16).collect()),
                Arc::new((0..w * h / 2).map(|i| (64 + (i * 13) % 896) as u16).collect()),
                Arc::new((0..w * h / 2).map(|i| (960 - (i * 5) % 896) as u16).collect()),
            ],
            chroma: Chroma::C422,
            bits: 10,
            alpha: None,
        },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Default::default(),
    });
    let f32_layer: Vec<f32> = (0..w * h * 4).map(|i| ((i * 37) % 1000) as f32 / 1000.0 * if i % 4 == 3 { 1.0 } else { 0.6 }).collect();
    let rgbaf = Arc::new(VideoFrame::rgba_f32(w, h, f32_layer.clone()));
    let layers = FramePlan::Layers {
        width: w as usize,
        height: h as usize,
        layers: vec![
            PlanLayer { frame: yuv16, matrix: Affine::IDENTITY, opacity: 1.0, blend: Blend::Normal, fx: None, input: None },
            PlanLayer { frame: rgbaf, matrix: Affine::scale(0.5, 0.5), opacity: 0.8, blend: Blend::Normal, fx: None, input: None },
        ],
    };
    let image = FramePlan::Image(filmcraft_render::Image { w: w as usize, h: h as usize, px: f32_layer });
    // Both upload modes: half floats (forced, so devices with 16-bit normalized textures cover it
    // too) and the codes as they are where the device has them. A plan is prepared for the mode
    // of the compositor that draws it, as the frame workers do (`prepare_with` with
    // `uploads_raw_16bit`); mixing the modes is a different picture by up to a level, which
    // `raw_16bit_planes_match_half_floats` bounds (it is exact on some GPUs, not on lavapipe).
    let modes: &[bool] = if GpuCompositor::new(&dev, &q).uploads_raw_16bit() { &[false, true] } else { &[false] };
    for plan in [layers, image] {
        for &raw16 in modes {
            let mut a = GpuCompositor::new(&dev, &q);
            a.raw16 = raw16;
            a.composite(&plan);
            let inline = a.read_output().expect("readback");
            let mut b = GpuCompositor::new(&dev, &q);
            b.raw16 = raw16;
            let prep = prepare_with(&plan, raw16);
            assert!(prep.bytes() > 0);
            b.composite_prepared(&plan, Some(&prep));
            let prepared = b.read_output().expect("readback");
            assert!(inline == prepared, "prepared upload differs (raw 16-bit uploads: {raw16})");
        }
    }
}

/// The upload cache is keyed by pixel-buffer address, so it must keep the buffer alive: otherwise
/// a new frame allocated at a freed frame's address is drawn with the stale texture (seen as
/// whole frames from a previous composite in `crates/golden` GPU parity).
#[test]
fn upload_cache_keeps_buffers_alive() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let px = Arc::new(vec![200u8; 16 * 8 * 4]);
    let frame = Arc::new(VideoFrame { width: 16, height: 8, data: PixelData::Rgba8(px.clone()), ..(*yuv_frame(16, 8)).clone() });
    let plan = FramePlan::Layers {
        width: 16,
        height: 8,
        layers: vec![PlanLayer { frame, matrix: Affine::IDENTITY, opacity: 1.0, blend: Blend::Normal, fx: None, input: None }],
    };
    c.composite(&plan);
    drop(plan);
    assert!(Arc::strong_count(&px) > 1, "cached upload must own its pixel buffer");
}

/// The WGSL tetrahedral LUT matches `Lut3d::apply` on the CPU.
#[test]
fn gpu_lut_matches_cpu_tetrahedral() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let g = GpuLut::new(&dev, &q);
    for size in [2usize, 17, 33, 65] {
        let mut lut = filmcraft_color::Lut3d::from_fn(size, |c| {
            [(c[0] * c[1] + c[2] * c[2]).sin(), c[1].powf(0.45) * (1.0 - 0.3 * c[0]), (c[0] - c[2]).abs() + 0.1 * c[1]]
        });
        if size == 17 {
            lut.domain_min = [-0.1, 0.0, 0.0];
            lut.domain_max = [1.2, 1.0, 2.0];
        }
        let mut s = 99u64;
        let mut px = Vec::new();
        for _ in 0..70_000 {
            for k in 0..4 {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                px.push(if k == 3 { 0.5 } else { (s % 10_001) as f32 / 10_000.0 * 1.2 - 0.1 });
            }
        }
        let gpu = g.apply(&lut, &px).expect("gpu lut");
        let mut worst = 0f32;
        for (i, p) in px.as_chunks::<4>().0.iter().enumerate() {
            let c = lut.apply([p[0], p[1], p[2]]);
            for k in 0..3 {
                worst = worst.max((c[k] - gpu[i * 4 + k]).abs());
            }
            assert_eq!(gpu[i * 4 + 3], 0.5);
        }
        eprintln!("LUT {size}³: max |cpu − gpu| = {worst:e}");
        assert!(worst < 1e-4, "size {size}: max |cpu - gpu| = {worst}");
    }
}

fn test_masks(scale: f32) -> Vec<filmcraft_render::mask::FlatMask> {
    use filmcraft_project::{Mask, MaskMode, MaskPath, ParamValue};
    let mut a = Mask::new("a", MaskPath::ellipse(Vec2::new(150.0, 90.0), Vec2::new(90.0, 55.0)));
    a.feather.value = ParamValue::Float(24.0);
    a.expansion.value = ParamValue::Float(6.0);
    let mut b = Mask::new("b", MaskPath::polygon(&[Vec2::new(40.0, 20.0), Vec2::new(260.0, 50.0), Vec2::new(120.0, 170.0)]));
    b.mode = MaskMode::Subtract;
    b.feather.value = ParamValue::Float(0.0);
    b.opacity.value = ParamValue::Float(70.0);
    let mut c = Mask::new("c", MaskPath::rect(200.0, 100.0, 300.0, 175.0));
    c.mode = MaskMode::Difference;
    c.inverted = true;
    c.feather.value = ParamValue::Float(3.5);
    filmcraft_render::mask::prepare(&[a, b, c], filmcraft_time::Tick(0), scale)
}

#[test]
fn gpu_mask_coverage_matches_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let g = crate::GpuMask::new(&dev, &q);
    for scale in [1.0f32, 0.5] {
        let masks = test_masks(scale);
        let (w, h) = ((320.0 * scale) as usize, (180.0 * scale) as usize);
        let cpu = filmcraft_render::mask::coverage(&masks, w, h).unwrap();
        let gpu = g.coverage(&masks, w, h).expect("gpu coverage");
        let worst = cpu.iter().zip(&gpu).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        eprintln!("mask coverage @{scale}: max |cpu − gpu| = {worst:e}");
        assert!(worst < 2e-4, "scale {scale}: {worst}");
        assert!(cpu.iter().any(|v| *v > 0.99) && cpu.iter().any(|v| *v < 0.01) && cpu.iter().any(|v| *v > 0.2 && *v < 0.8));
    }
}

#[test]
fn gpu_masked_mix_matches_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let g = crate::GpuMask::new(&dev, &q);
    let masks = test_masks(1.0);
    let (w, h) = (320usize, 180usize);
    let original = filmcraft_render::Image { w, h, px: (0..w * h * 4).map(|i| ((i * 37) % 101) as f32 / 100.0).collect() };
    let mut effected = original.clone();
    effected.px.iter_mut().for_each(|v| *v = 1.0 - *v * 0.5);
    let gpu = g.mix(&masks, w, h, &original.px, &effected.px).expect("gpu mix");
    let cov = filmcraft_render::mask::coverage(&masks, w, h).unwrap();
    let mut cpu = effected.clone();
    filmcraft_render::mask::mix(&mut cpu, &original, &cov);
    let worst = cpu.px.iter().zip(&gpu).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    eprintln!("masked mix: max |cpu − gpu| = {worst:e}");
    assert!(worst < 2e-4, "{worst}");
}

/// A 4:4:4 grey picture with an alpha plane that ramps from transparent (left) to opaque (right).
fn yuv_alpha_frame(w: u32, h: u32, bits: u32) -> Arc<VideoFrame> {
    let n = (w * h) as usize;
    let max = (1u32 << bits) - 1;
    let ramp = |i: usize| ((i % w as usize) as u32 * max / (w - 1)) as u16;
    let data = if bits == 8 {
        PixelData::Yuv8 {
            planes: [Arc::new(vec![180u8; n]), Arc::new(vec![100u8; n]), Arc::new(vec![170u8; n])],
            chroma: Chroma::C444,
            alpha: Some(Arc::new((0..n).map(|i| ramp(i) as u8).collect())),
        }
    } else {
        let s = |v: u32| (v << (bits - 8)) as u16;
        PixelData::Yuv16 {
            planes: [Arc::new(vec![s(180); n]), Arc::new(vec![s(100); n]), Arc::new(vec![s(170); n])],
            chroma: Chroma::C444,
            bits,
            alpha: Some(Arc::new((0..n).map(ramp).collect())),
        }
    };
    Arc::new(VideoFrame { width: w, height: h, data, color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts: Default::default() })
}

/// A Y'CbCr layer with an alpha plane (ProRes 4444) is drawn with its alpha: the GPU result matches
/// the CPU compositor over an opaque background. (It used to draw such a layer opaque.)
#[test]
fn gpu_draws_yuv_alpha_plane_like_the_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (w, h) = (320usize, 180usize);
    let pixels = filmcraft_media::generators::render(
        &filmcraft_media::Generator::Demo(filmcraft_media::DemoScene::OceanSunset),
        320,
        180,
        1.0,
        24,
        filmcraft_time::FrameRate::FPS_24,
    )
    .unwrap();
    let background = Arc::new(VideoFrame::rgba8(320, 180, pixels));
    for bits in [8, 10, 12] {
        let mut c = GpuCompositor::new(&dev, &q);
        let plan = FramePlan::Layers {
            width: w,
            height: h,
            layers: vec![
                PlanLayer { frame: background.clone(), matrix: Affine::IDENTITY, opacity: 1.0, blend: Blend::Normal, fx: None, input: None },
                PlanLayer { frame: yuv_alpha_frame(320, 180, bits), matrix: Affine::IDENTITY, opacity: 0.9, blend: Blend::Normal, fx: None, input: None },
            ],
        };
        let cpu = execute_cpu(&plan).over_black_rgba8();
        c.composite(&plan);
        let (_, _, gpu) = c.read_output().expect("readback");
        let mut diffs: Vec<u32> =
            cpu.chunks(4).zip(gpu.chunks(4)).map(|(a, b)| (0..3).map(|k| (a[k] as i32 - b[k] as i32).unsigned_abs()).max().unwrap_or(0)).collect();
        diffs.sort_unstable();
        let (p99, max) = (diffs[diffs.len() * 99 / 100], diffs[diffs.len() - 1]);
        assert!(p99 <= 3 && max <= 8, "{bits}-bit: p99 {p99}, max {max}");
        // the transparent left edge shows the background, the opaque right edge the layer
        let at = |img: &[u8], x: usize| (img[(90 * w + x) * 4], img[(90 * w + x) * 4 + 1], img[(90 * w + x) * 4 + 2]);
        let bg = execute_cpu(&FramePlan::Layers {
            width: w,
            height: h,
            layers: vec![PlanLayer { frame: background.clone(), matrix: Affine::IDENTITY, opacity: 1.0, blend: Blend::Normal, fx: None, input: None }],
        })
        .over_black_rgba8();
        let (l, r, b0) = (at(&gpu, 1), at(&gpu, w - 2), at(&bg, 1));
        assert!((l.0 as i32 - b0.0 as i32).abs() <= 6 && (l.1 as i32 - b0.1 as i32).abs() <= 6, "{bits}-bit: left edge {l:?} vs background {b0:?}");
        assert!(r != at(&bg, w - 2), "{bits}-bit: right edge {r:?} should differ from the background");
    }
}

#[test]
fn fast_half_float_conversion_matches_the_reference_for_every_value() {
    for h in 0..=u16::MAX {
        let (fast, slow) = (f16_to_f32_fast(h), f16_to_f32(h));
        assert!(fast.to_bits() == slow.to_bits() || (fast.is_nan() && slow.is_nan()), "{h:#06x}: {fast} vs {slow}");
    }
}

/// HDR and wide-gamut Y'CbCr on a Rec. 709 sequence (#965): the shader's colour management
/// (curve, HLG OOTF, BT.2446 A / BT.2390 tone mapping, BT.2020 → 709, desaturation) matches the CPU
/// running the same `InputTransform`.
#[test]
fn hdr_input_gpu_matches_cpu() {
    use filmcraft_color::{ColorInfo, ColorPipeline, ColorSpace, InputTransform, Matrix, Primaries, Transfer};
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    // a 10-bit luma ramp (to the top code) under neutral, saturated and extreme chroma, 4:4:4
    let (w, h) = (256u32, 6u32);
    let chroma = [(512, 512), (300, 760), (760, 300), (64, 512), (960, 960), (512, 64)];
    let y: Vec<u16> = (0..h).flat_map(|_| (0..w).map(|x| (64 + x * 876 / 255) as u16)).collect();
    let cb: Vec<u16> = (0..h).flat_map(|r| std::iter::repeat_n(chroma[r as usize].0, w as usize)).collect();
    let cr: Vec<u16> = (0..h).flat_map(|r| std::iter::repeat_n(chroma[r as usize].1, w as usize)).collect();
    let data = PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb.clone()), Arc::new(cr.clone())], chroma: Chroma::C444, bits: 10, alpha: None };
    let hdr = |transfer| ColorInfo { matrix: Matrix::Bt2020Ncl, transfer, primaries: Primaries::Bt2020, range: Range::Limited };
    let broadcast = ColorPipeline { hlg_sdr: filmcraft_color::HlgSdr::Bt2446, ..ColorPipeline::REC709 };
    let cases = [
        ("HLG OOTF", hdr(Transfer::Hlg), None, ColorPipeline::REC709),
        ("HLG BT.2446 A", hdr(Transfer::Hlg), None, broadcast),
        ("HLG full range", ColorInfo { range: Range::Full, ..hdr(Transfer::Hlg) }, None, ColorPipeline::REC709),
        ("PQ", hdr(Transfer::Pq), None, ColorPipeline::REC709),
        ("PQ 4000 cd/m²", hdr(Transfer::Pq), Some(4000.0), ColorPipeline::REC709),
        ("BT.2020 SDR", ColorInfo { primaries: Primaries::Bt2020, ..ColorInfo::REC709 }, None, ColorPipeline::REC709),
    ];
    for (name, color, peak, pipe) in cases {
        let data = if color.range == Range::Full {
            let y = (0..h).flat_map(|_| (0..w).map(|x| (x * 1023 / 255) as u16)).collect();
            PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb.clone()), Arc::new(cr.clone())], chroma: Chroma::C444, bits: 10, alpha: None }
        } else {
            data.clone()
        };
        let frame = Arc::new(VideoFrame { width: w, height: h, data: data.clone(), color, par: (1, 1), pts: Default::default() });
        let cs = ColorSpace::from_info(&color);
        let t = Arc::new(InputTransform::new(cs, color.range, &pipe, peak));
        assert!(t.gpu_params().is_some(), "{name}");
        let layer = PlanLayer { input: Some(t), ..PlanLayer::new(frame.clone(), Affine::IDENTITY, 1.0, Blend::Normal) };
        let plan = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![layer] };
        let cpu = execute_cpu(&plan).over_black_rgba8();
        c.composite(&plan);
        let (_, _, gpu) = c.read_output().expect("readback");
        let error = cpu.iter().zip(&gpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        c.composite_prepared(&plan, Some(&prepare(&plan)));
        assert_eq!(c.read_output().expect("prepared readback").2, gpu, "{name}: prepared matches inline upload");
        // and the stage does something: the default decode of the same frame is far off
        let plain = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
        c.composite(&plain);
        let (_, _, unmanaged) = c.read_output().expect("readback");
        let apart = cpu.iter().zip(&unmanaged).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        eprintln!("{name}: max error {error}, unmanaged differs by up to {apart}");
        assert!(error <= 2, "{name}: GPU differs from the CPU by up to {error} codes");
        assert!(apart > 20, "{name}: colour management changed nothing ({apart})");
    }
}

/// HLG media in an SDR sequence (`HlgSdr::Ootf`): the shader, run with the weights and exponent
/// `gpu_params` takes from craft-libs' OOTF, gives craft-libs' reference SDR light for each
/// reference HLG signal. The sequence is wide gamut, so the light stays on BT.2020 primaries, as
/// the reference values are.
#[test]
fn hlg_to_sdr_in_the_shader_gives_the_shared_reference_light() {
    use craft_color_transform::hlg::REFERENCES;
    use filmcraft_color::{ColorInfo, ColorPipeline, ColorSpace, InputTransform, Primaries};
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    // one pixel per reference: its R'G'B' as full-range 16-bit BT.2020 Y'CbCr 4:4:4
    let (kr, kb) = Matrix::Bt2020Ncl.kr_kb();
    let (kr, kb) = (f64::from(kr), f64::from(kb));
    let code = |v: f64| (v * 65535.0).round().clamp(0.0, 65535.0) as u16;
    let (mut y, mut cb, mut cr) = (Vec::new(), Vec::new(), Vec::new());
    for r in REFERENCES {
        let [red, green, blue] = r.signal.map(f64::from);
        let luma = kr * red + (1.0 - kr - kb) * green + kb * blue;
        y.push(code(luma));
        cb.push(code((blue - luma) / (2.0 * (1.0 - kb)) + 32768.0 / 65535.0));
        cr.push(code((red - luma) / (2.0 * (1.0 - kr)) + 32768.0 / 65535.0));
    }
    let width = REFERENCES.len() as u32;
    let color = ColorInfo { matrix: Matrix::Bt2020Ncl, transfer: Transfer::Hlg, primaries: Primaries::Bt2020, range: Range::Full };
    let data = PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb), Arc::new(cr)], chroma: Chroma::C444, bits: 16, alpha: None };
    let frame = Arc::new(VideoFrame { width, height: 1, data, color, par: (1, 1), pts: Default::default() });
    let pipe = ColorPipeline { wide_gamut: true, ..ColorPipeline::REC709 };
    let t = Arc::new(InputTransform::new(ColorSpace::Rec2100Hlg, Range::Full, &pipe, None));
    let layer = PlanLayer { input: Some(t), ..PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal) };
    let plan = FramePlan::Layers { width: width as usize, height: 1, layers: vec![layer] };
    let (_, _, light) = c.render_export_prepared(&plan, None).expect("readback");
    let (pixels, _) = light.as_chunks::<4>();
    assert_eq!(pixels.len(), REFERENCES.len());
    for (r, got) in REFERENCES.iter().zip(pixels) {
        // the 16-bit codes (uploaded as they are or as half floats) and the half-float
        // accumulator round the light by up to about 1e-3
        let near = (0..3).all(|i| (f64::from(got[i]) - r.sdr[i]).abs() <= 1e-3 + 2e-3 * r.sdr[i]);
        assert!(near, "{}: the shader gives {:?}, the reference is {:?}", r.name, &got[..3], r.sdr);
    }
}

#[test]
fn gpu_adjustment_step_matches_cpu_between_layers() {
    use filmcraft_project::ParamValue;
    use filmcraft_render::gpufx::FxOp;
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let (w, h) = (128usize, 72usize);
    // a soft picture at 70 % opacity: the canvas under the adjustment layer is partly transparent
    let below = {
        let px = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
                [x, y, 0.5 * (1.0 - x), 1.0]
            })
            .collect();
        PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w as u32, h as u32, px)), Affine::IDENTITY, 0.7, Blend::Normal)
    };
    // an opaque blue box above the adjustment layer, which must stay untouched
    let above = {
        let px = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                if (40..70).contains(&x) && (20..40).contains(&y) { [0.0, 0.0, 1.0, 1.0] } else { [0.0; 4] }
            })
            .collect();
        PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w as u32, h as u32, px)), Affine::IDENTITY, 1.0, Blend::Normal)
    };
    let effect = |id: &str, params: &[(&str, f64)]| {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        for (p, v) in params {
            e.param_mut(p).unwrap().value = ParamValue::Float(*v);
        }
        e
    };
    let cx = filmcraft_render::effects::FxCtx {
        t: filmcraft_time::Tick::ZERO,
        px_scale: 1.0,
        mask_scale: 1.0,
        seconds: 0.0,
        timecode: "",
        clip_name: "",
        project: None,
        env: None,
        frame_rate: 24.0,
        working: filmcraft_color::WorkingSpace::Rec709,
    };
    let chain = [
        effect("proc_amp", &[("brightness", 20.0)]),
        effect("gaussian_blur", &[("blurriness", 8.0)]),
        effect("lumetri", &[("contrast", 20.0), ("exposure", -0.25), ("vignette_amount", -3.0)]),
    ];
    let ops: Vec<FxOp> = chain.iter().map(|e| FxOp::eval(e, &cx, w, h).filter(FxOp::gpu_ok).expect("GPU op")).collect();
    let plan =
        FramePlan::Composite { width: w, height: h, steps: vec![PlanStep::Layers(vec![below]), PlanStep::Adjust { ops }, PlanStep::Layers(vec![above])] };
    let reference = execute_cpu(&plan);
    // with the effect stage the step runs on the GPU; without one (a device that fails its
    // validation) the frame is composited on the CPU, with the same picture
    for stage in [true, false] {
        let mut c = GpuCompositor::new(&dev, &q);
        if stage && c.fx.is_none() {
            eprintln!("no effect stage on this device; skipping its half");
            continue;
        }
        if !stage {
            c.fx = None;
        }
        // the Program monitor's path (sRGB over black)
        c.composite_prepared(&plan, Some(&prepare(&plan)));
        if stage {
            // the next frame reuses the step's working textures instead of making them again
            let created = c.fx.as_ref().map(fx::FxStage::created);
            c.composite_prepared(&plan, Some(&prepare(&plan)));
            assert_eq!(c.fx.as_ref().map(fx::FxStage::created), created, "the second frame made new working textures");
        }
        let (_, _, gpu) = c.read_output().expect("readback");
        let mut diffs: Vec<u32> = reference
            .over_black_rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(gpu.as_chunks::<4>().0)
            .map(|(a, b)| (0..3).map(|k| a[k].abs_diff(b[k]) as u32).max().unwrap())
            .collect();
        diffs.sort_unstable();
        let p99 = diffs[diffs.len() * 99 / 100];
        let mean = diffs.iter().sum::<u32>() as f64 / diffs.len() as f64;
        eprintln!("adjustment step, stage {stage}: p99 {p99}, mean {mean:.3}");
        assert!(p99 <= 6 && mean < 1.5, "adjustment step, stage {stage}: p99 {p99}, mean {mean}");
        // the export's path (linear premultiplied f32, no resolve)
        let (ew, eh, px) = c.render_export_prepared(&plan, Some(&prepare(&plan))).expect("export render");
        assert_eq!((ew as usize, eh as usize), (w, h));
        let worst = px.iter().zip(&reference.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        eprintln!("adjustment step, stage {stage}, export: max |GPU - CPU| {worst}");
        assert!(worst < 0.02, "stage {stage}: export render of the adjustment step differs by {worst}");
        let i = (30 * w + 55) * 4;
        assert_eq!(px.get(i..i + 4), Some(&[0.0, 0.0, 1.0, 1.0][..]), "the layer above the adjustment layer is untouched");
        let (ew8, eh8, rgba8) = c.render_export_rgba8_prepared(&plan, Some(&prepare(&plan))).expect("export rgba8 render");
        assert_eq!((ew8 as usize, eh8 as usize), (w, h));
        assert_eq!(rgba8, filmcraft_render::Image { w, h, px }.over_black_rgba8(), "stage {stage}: export rgba8 matches float export over black");
        let want = if stage { (4, 0) } else { (0, 3) };
        assert_eq!((c.gpu_adjustments, c.cpu_adjustments), want, "stage {stage}");
    }
}

/// Regression for #3418: several threads creating instances and devices, using them and dropping
/// them at once deadlocked inside the NVIDIA driver (Vulkan loader critical section in
/// `vkDestroyDevice` against other devices' `create_texture`/`submit`, plus WGL threads started by
/// GL-enabled instances). Each thread makes its own instance and device, as concurrent windows and exports do.
#[test]
fn many_threads_create_use_and_drop_devices_at_once() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    const THREADS: usize = 16;
    const ROUNDS: usize = 4;
    let (tx, rx) = mpsc::channel();
    for _ in 0..THREADS {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut used = 0usize;
            for _ in 0..ROUNDS {
                let Some((device, queue)) = device() else { break };
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::RED), store: wgpu::StoreOp::Store },
                    })],
                    ..Default::default()
                }));
                queue.submit([enc.finish()]);
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                used += 1;
                drop((view, tex, queue, device));
            }
            let _ = tx.send(used);
        });
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_secs(120);
    for i in 0..THREADS {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(rx.recv_timeout(left).is_ok(), "only {i} of {THREADS} threads finished within 120 s: device setup deadlocked");
    }
}

/// Require an adapter for the explicit lifecycle regressions; absence is not a passing skip.
fn retained_readback_compositor() -> GpuCompositor {
    let (dev, q) = device().expect("GPU adapter required for explicit readback regression");
    let mut compositor = GpuCompositor::new(&dev, &q);
    compositor.accum_readback_buf = Some((
        dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback-cleanup-regression"),
            size: 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        }),
        256,
    ));
    compositor
}

/// Failed buffers must leave the cache; a new copy must recreate usable staging storage.
fn assert_readback_retired_and_rendering_recovers(compositor: &mut GpuCompositor) {
    assert!(compositor.accum_readback_buf.is_none(), "failed staging buffer remained cached");
    let plan = FramePlan::Layers { width: 1, height: 1, layers: vec![] };
    let (width, height, rgba) = compositor.render_export_prepared(&plan, None).expect("readback recovers with new staging storage");
    assert_eq!((width, height, rgba.len()), (1, 1, 4));
    assert!(compositor.accum_readback_buf.is_some(), "successful readback must retain its cache");
    let again = compositor.read_accumulator().expect("successful staging storage remains reusable");
    assert_eq!(again, (width, height, rgba));
}

/// A wait failure after a real completed map must not retain the failed staging storage.
#[test]
#[ignore = "requires a working GPU adapter for staging-buffer lifecycle verification"]
fn accumulator_readback_retires_after_failed_wait() {
    let mut compositor = retained_readback_compositor();
    assert!(
        compositor
            .map_accumulator_with_wait((1, 1, 256), |device, rx| {
                assert!(wait_mapped(device, rx).is_some());
                None
            })
            .is_none()
    );
    assert_readback_retired_and_rendering_recovers(&mut compositor);
}

/// Reject hostile conversion dimensions without retaining a successfully mapped buffer.
#[test]
#[ignore = "requires a working GPU adapter for staging-buffer lifecycle verification"]
fn accumulator_readback_retires_after_rejected_conversion() {
    let mut compositor = retained_readback_compositor();
    assert!(compositor.map_accumulator_with_wait((u32::MAX, u32::MAX, 256), wait_mapped).is_none());
    assert_readback_retired_and_rendering_recovers(&mut compositor);
}

/// Retire a still-pending map before the next copy/readback attempt uses the cache.
#[test]
#[ignore = "requires a working GPU adapter for staging-buffer lifecycle verification"]
fn accumulator_readback_retires_pending_map_after_failed_wait() {
    let mut compositor = retained_readback_compositor();
    assert!(compositor.map_accumulator_with_wait((1, 1, 256), |_, _| None).is_none());
    assert_readback_retired_and_rendering_recovers(&mut compositor);
}

/// Real callback rejection may already leave native storage unmapped; do not unmap it twice.
#[test]
#[ignore = "requires a working GPU adapter for staging-buffer lifecycle verification"]
fn accumulator_readback_retires_rejected_native_map() {
    let mut compositor = retained_readback_compositor();
    let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let observed = errors.clone();
    compositor.device.on_uncaptured_error(Arc::new(move |error| {
        observed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("{error}"));
    }));
    compositor.accum_readback_buf.as_ref().unwrap().0.destroy();
    assert!(
        compositor
            .map_accumulator_with_wait((1, 1, 256), |device, rx| {
                device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(MAP_TIMEOUT) }).unwrap();
                assert!(matches!(rx.recv_timeout(MAP_TIMEOUT), Ok(Err(_))), "expected an actual rejected map callback");
                None
            })
            .is_none()
    );
    assert_readback_retired_and_rendering_recovers(&mut compositor);
    assert!(
        !errors.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|error| error.contains("Buffer is not mapped")),
        "cleanup attempted to unmap an already rejected mapping"
    );
}

/// The read-back conversion gives the same values as converting each half on its own (every one
/// of the 65 536 halves, NaNs as NaNs), skips each row's padding, and reports a missing row
/// instead of leaving stale values.
#[test]
fn readback_rows_convert_like_each_half() {
    // every half once, as 64 rows of 256 pixels, rows padded to 2304 bytes
    let (width, height) = (256usize, 64usize);
    let row = (width * 8).div_ceil(256) * 256 + 256;
    let halves: Vec<u16> = (0..=u16::MAX).collect();
    let mut bytes = vec![0xAAu8; row * height];
    for (y, src) in halves.chunks_exact(width * 4).enumerate() {
        for (x, h) in src.iter().enumerate() {
            bytes[y * row + x * 2..y * row + x * 2 + 2].copy_from_slice(&h.to_le_bytes());
        }
    }
    let mut out = vec![0f32; width * height * 4];
    assert!(f16_rows_to_f32(&bytes, &mut out, width, row));
    for (&h, &got) in halves.iter().zip(&out) {
        let want = f16_to_f32(h);
        assert!(got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan()), "half {h:#06x}: {got} instead of {want}");
    }

    let (width, height) = (37usize, 53usize);
    // rows padded to 256 bytes, as `copy_accumulator` lays them out
    let row = (width * 8).div_ceil(256) * 256;
    let halves: Vec<u16> = (0..width * height * 4).map(|i| f32_to_f16((i as f32 * 0.37).sin() * 4.0)).collect();
    let mut bytes = vec![0xAAu8; row * height];
    for (y, src) in halves.chunks_exact(width * 4).enumerate() {
        for (x, h) in src.iter().enumerate() {
            bytes[y * row + x * 2..y * row + x * 2 + 2].copy_from_slice(&h.to_le_bytes());
        }
    }
    let mut out = vec![f32::NAN; width * height * 4];
    assert!(f16_rows_to_f32(&bytes, &mut out, width, row));
    let expected: Vec<f32> = halves.iter().map(|&h| f16_to_f32(h)).collect();
    assert_eq!(out, expected);
    // the last row cut short: not converted
    let mut short = vec![0f32; width * height * 4];
    assert!(!f16_rows_to_f32(&bytes[..row * (height - 1) + width * 8 - 2], &mut short, width, row));
    assert!(!f16_rows_to_f32(&bytes, &mut short, 0, row));
}

#[test]
fn output_readback_retires_after_failed_wait_and_recovers() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut compositor = GpuCompositor::new(&dev, &q);
    let prime_buf = |c: &mut GpuCompositor| {
        c.output_readback_buf = Some((
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some("output-readback-cleanup"),
                size: 256,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
            256,
        ));
    };
    let assert_recovers = |c: &mut GpuCompositor| {
        assert!(c.output_readback_buf.is_none(), "failed output staging buffer remained cached");
        let plan = FramePlan::Layers { width: 1, height: 1, layers: vec![] };
        let (width, height, rgba) = c.render_export_rgba8_prepared(&plan, None).expect("output readback recovers with new staging storage");
        assert_eq!((width, height, rgba.as_slice()), (1, 1, &[0, 0, 0, 255][..]));
        assert!(c.output_readback_buf.is_some(), "successful output readback must retain its cache");
    };

    // 1. Wait fails after map completes.
    prime_buf(&mut compositor);
    assert!(
        compositor
            .map_output_with_wait((1, 1, 256), |device, rx| {
                assert!(wait_mapped(device, rx).is_some());
                None
            })
            .is_none()
    );
    assert_recovers(&mut compositor);

    // 2. Wait fails while map is still pending.
    prime_buf(&mut compositor);
    assert!(compositor.map_output_with_wait((1, 1, 256), |_, _| None).is_none());
    assert_recovers(&mut compositor);

    // 3. Hostile / out-of-range dimensions retire the mapped buffer.
    prime_buf(&mut compositor);
    assert!(compositor.map_output_with_wait((u32::MAX, u32::MAX, 256), wait_mapped).is_none());
    assert_recovers(&mut compositor);
}

/// The WGSL shaders parse and validate (via `wgpu::naga`) without a device, so a typo in a
/// shader cannot slip through a test run that has no GPU adapter.
#[test]
fn transition_and_fx_wgsl_parse_and_validate() {
    for (name, src) in [("transition.wgsl", include_str!("transition.wgsl")), ("fx.wgsl", include_str!("fx.wgsl"))] {
        let module = match wgpu::naga::front::wgsl::parse_str(src) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{name}: parse error: {e:?}");
                panic!("{name} does not parse");
            }
        };
        let mut validator = wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::all());
        if let Err(e) = validator.validate(&module) {
            eprintln!("{name}: validation error: {e:?}");
            panic!("{name} does not validate");
        }
    }
}

/// A 192x108 test pattern in linear premultiplied RGBA f32, snapped to the half-float grid the
/// GPU compositor's accumulator uses, so the source draw is lossless and the CPU reference runs
/// the exact same pixels: a diagonal sweep with an opaque (fully premultiplied-1 alpha) base.
/// `flip` mirrors the sweep for the two sides of the same frame.
fn blur_dissolve_pattern(w: u32, h: u32, flip: bool) -> Vec<f32> {
    let half = |v: f32| f16_to_f32(f32_to_f16(v));
    let mut px = vec![0.0f32; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let u = y as f32 / h as f32;
            let s = x as f32 / w as f32;
            let p = if flip { 1.0 - u } else { u };
            let i = ((y * w + x) * 4) as usize;
            px[i] = half(0.5 + 0.5 * (s * std::f32::consts::TAU).sin());
            px[i + 1] = half(p * 0.9);
            px[i + 2] = half(1.0 - p * 0.9);
            px[i + 3] = 1.0;
        }
    }
    px
}

fn blur_dissolve_gpu_plan(w: u32, h: u32, px_a: &[f32], px_b: &[f32], progress: f32) -> FramePlan {
    let side = |px: &[f32]| PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w, h, px.to_vec())), Affine::IDENTITY, 1.0, Blend::Normal);
    FramePlan::Composite {
        width: w as usize,
        height: h as usize,
        steps: vec![PlanStep::Transition {
            inputs: [vec![side(px_a)], vec![side(px_b)]],
            // the default 40 px blur (sigma 20) — the full-strength Blur Dissolve
            effect: filmcraft_project::find_effect("blur_dissolve").unwrap().instance(),
            progress,
            scale: 1.0,
            blend: Blend::Normal,
        }],
    }
}

/// Blur Dissolve (blur 40, sigma 20) on the GPU: each side's blur must match the CPU's blurs
/// (the same box radii, the same box passes, the same skip below 0.3), to 1e-4 — and the full
/// composite must agree with the CPU reference plan.
#[test]
fn blur_dissolve_blur_40_matches_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    if c.fx.is_none() {
        // no effect stage (e.g. a software device without compute): a Blur Dissolve with a real
        // blur cannot run on the GPU here, so the parity check is impossible
        eprintln!("no GPU effect stage; skipping");
        return;
    }
    let (w, h) = (192u32, 108u32);
    let px_a = blur_dissolve_pattern(w, h, false);
    let px_b = blur_dissolve_pattern(w, h, true);
    for progress in [0.1, 0.5, 0.9] {
        // The blur the CPU applies (per side, with the lerp gates), the radii the effect
        // stage runs, and the lerp k that follows them.
        let effect = filmcraft_project::find_effect("blur_dissolve").unwrap().instance();
        let (sa, sb, k) = super::transition::blur_dissolve_sides(&effect, progress, 1.0);
        let gate_a = k < 1.0;
        let gate_b = k > 0.0;
        let sides: Vec<(&[f32], f32, bool)> = vec![(&px_a, sa, gate_a), (&px_b, sb, gate_b)];
        for (side_px, sigma, gate) in sides {
            // CPU reference: the gaussian the CPU's `blurred` runs (nothing below 0.3).
            let mut cpu = filmcraft_render::Image::new(w as usize, h as usize);
            cpu.px.copy_from_slice(side_px);
            if gate && sigma.is_finite() && sigma > 0.3 {
                filmcraft_render::effects::gaussian(&mut cpu, sigma, sigma, true);
            }
            // GPU: the same box passes through the effect stage, via `effect_image`.
            let ops = if gate && sigma.is_finite() && sigma > 0.3 {
                vec![filmcraft_render::gpufx::FxOp::Gaussian {
                    rx: super::transition::gaussian_radii(w, sigma),
                    ry: super::transition::gaussian_radii(h, sigma),
                    repeat: true,
                }]
            } else {
                Vec::new()
            };
            let fx = filmcraft_render::plan::LayerFx { size: (w, h), decimation: 1, turns: 0, ops };
            let frame = VideoFrame::rgba_f32(w, h, side_px.to_vec());
            let (gw, gh, gpu) = c.effect_image(&frame, &fx).expect("blur effect image");
            assert_eq!((gw, gh), (w, h));
            assert_eq!(gpu.len(), cpu.px.len());
            let max = max_px_diff(&gpu, &cpu.px);
            eprintln!("progress {progress} side sigma {sigma:.3}: blur max abs diff {max:.2e}");
            assert!(max <= 1e-4, "progress {progress}: side blur differs by {max}");
        }

        // Full plan: blur both sides, lerp by k — against the CPU's real transition path.
        let plan = blur_dissolve_gpu_plan(w, h, &px_a, &px_b, progress);
        let cpu = execute_cpu(&plan);
        let gpu_before = c.gpu_transitions;
        let cpu_before = c.cpu_transitions;
        c.composite(&plan);
        assert_eq!(c.gpu_transitions, gpu_before + 1, "progress {progress}: blur_dissolve stayed on the GPU");
        assert_eq!(c.cpu_transitions, cpu_before, "progress {progress}: nothing fell back to the CPU");
        let (gw, gh, gpu) = c.read_accumulator().expect("readback");
        assert_eq!((gw, gh), (w, h));
        assert_eq!(gpu.len(), cpu.px.len());
        let max = max_px_diff(&gpu, &cpu.px);
        eprintln!("progress {progress}: full composite max abs diff {max:.2e}");
        // The accumulator stores Rgba16Float (half-float), so its quantization floor is ~4.9e-4;
        // this band still catches a wrong radius, sigma, side mixup or lerp k.
        assert!(max <= 4.9e-4 * 2.0, "progress {progress}: composite differs by {max}");
    }
}

/// A Blur Dissolve frame allocates its two full-resolution scratch targets (one per side); the
/// next plain composite releases them, so they do not stay resident between frames. The dissolve
/// frame still matches the CPU reference.
#[test]
fn blur_dissolve_scratch_slots_are_released_after_a_plain_composite() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    if c.fx.is_none() {
        // no effect stage: neither side could be blurred on the GPU, so no scratch slots
        // exist and the parity check is impossible
        eprintln!("no GPU effect stage; skipping");
        return;
    }
    let (w, h) = (192u32, 108u32);
    let px_a = blur_dissolve_pattern(w, h, false);
    let px_b = blur_dissolve_pattern(w, h, true);
    // the full-strength Blur Dissolve at the midpoint: both sides are blurred (k is 0.5)
    let plan = blur_dissolve_gpu_plan(w, h, &px_a, &px_b, 0.5);
    let gpu_before = c.gpu_transitions;
    c.composite(&plan);
    assert_eq!(c.gpu_transitions, gpu_before + 1, "blur_dissolve stayed on the GPU");
    // GPU vs CPU parity on the dissolve frame
    let cpu = execute_cpu(&plan);
    let (gw, gh, gpu) = c.read_accumulator().expect("readback");
    assert_eq!((gw, gh), (w, h));
    assert_eq!(gpu.len(), cpu.px.len());
    let max = max_px_diff(&gpu, &cpu.px);
    // The accumulator stores Rgba16Float (half-float), so its quantization floor is ~4.9e-4;
    // this band still catches a wrong side blur, radius or lerp k.
    assert!(max <= 4.9e-4 * 2.0, "blur dissolve differs by {max}");
    // both sides are blurred at this progress: both scratch slots are resident
    let resident = |c: &GpuCompositor| [c.transition_blurred[0].is_some(), c.transition_blurred[1].is_some()];
    assert_eq!(resident(&c), [true, true], "the blur dissolve keeps the scratch slots resident");
    // a plain composite frame reuses the compositor without the transition: the slots go away
    let plain = FramePlan::Layers {
        width: w as usize,
        height: h as usize,
        layers: vec![PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w, h, px_a.clone())), Affine::IDENTITY, 1.0, Blend::Normal)],
    };
    c.composite(&plain);
    assert_eq!(resident(&c), [false, false], "a plain composite keeps the scratch slots resident");
}

#[test]
fn zoom_blur_negative_strength_and_whip_unknown_direction_match_cpu() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut c = GpuCompositor::new(&dev, &q);
    let (w, h) = (96u32, 54u32);
    let px_a = blur_dissolve_pattern(w, h, false);
    let px_b = blur_dissolve_pattern(w, h, true);
    let side = |px: &[f32]| PlanLayer::new(Arc::new(VideoFrame::rgba_f32(w, h, px.to_vec())), Affine::IDENTITY, 1.0, Blend::Normal);

    let mut zoom = filmcraft_project::find_effect("zoom_blur").unwrap().instance();
    zoom.params.get_mut("strength").unwrap().value = filmcraft_project::ParamValue::Float(-80.0);
    let mut whip = filmcraft_project::find_effect("whip").unwrap().instance();
    whip.params.get_mut("direction").unwrap().value = filmcraft_project::ParamValue::Choice(4);

    for (label, effect) in [("zoom_blur negative strength", zoom), ("whip choice 4", whip)] {
        let plan = FramePlan::Composite {
            width: w as usize,
            height: h as usize,
            steps: vec![PlanStep::Transition { inputs: [vec![side(&px_a)], vec![side(&px_b)]], effect, progress: 0.5, scale: 1.0, blend: Blend::Normal }],
        };
        let gpu_before = c.gpu_transitions;
        c.composite(&plan);
        assert_eq!(c.gpu_transitions, gpu_before + 1, "{label}: drawn on the GPU");
        let (_, _, gpu) = c.read_accumulator().expect("readback");
        let max = max_px_diff(&gpu, &execute_cpu(&plan).px);
        assert!(max <= 2e-3, "{label}: GPU vs CPU differs by {max}");
    }
}
