use super::blend_tests::device;
use super::*;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_render::Blend;
use filmcraft_render::plan::execute_cpu;

#[test]
fn composition_picture_keeps_alpha_and_distinct_views_after_scratch_reuse() {
    #[derive(Debug)]
    struct Picture([f32; 4]);
    impl filmcraft_frame::CompositionPicture for Picture {
        fn render(&self, target: &mut dyn std::any::Any) -> Result<u64, String> {
            let t = target.downcast_mut::<CompositionTarget>().unwrap();
            let scratch = t
                .workspace
                .get_or_insert_with(|| {
                    Box::new(t.device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: 64,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }))
                })
                .downcast_ref::<wgpu::Buffer>()
                .unwrap();
            let bytes: Vec<_> = self.0.repeat(4).into_iter().flat_map(f32::to_le_bytes).collect();
            t.queue.write_buffer(scratch, 0, &bytes);
            t.output = Some(scratch.clone());
            Ok(bytes.len() as u64)
        }
        fn linear_pixels(&self) -> Result<Arc<Vec<f32>>, String> {
            Ok(Arc::new(self.0.repeat(4)))
        }
    }
    let Some((adapter, device, queue)) = super::blend_tests::device_and_adapter() else { return };
    let mut gpu = GpuCompositor::new(&device, &queue).with_adapter(&adapter);
    let layer = |rgba, dx| {
        let frame = VideoFrame { data: PixelData::Composition(Arc::new(Picture(rgba))), ..VideoFrame::transparent_f32(2, 2) };
        PlanLayer::new(Arc::new(frame), Affine::translate(dx, 0.), 1., Blend::Normal)
    };
    let plan = FramePlan::Layers { width: 3, height: 2, layers: vec![layer([1., 0., 0., 1.], 0.), layer([0., 0.5, 0., 0.5], 1.)] };
    let expected = execute_cpu(&plan).over_black_rgba8();
    let actual = gpu.render_export_rgba8_prepared(&plan, None).unwrap().2;
    assert_eq!(gpu.composition_frames, 2);
    assert_eq!(gpu.composition_fallbacks, 0);
    assert_eq!(actual.len(), expected.len());
    assert!(actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2));
    gpu.release_playback_frames();
    assert!(gpu.composition.as_ref().unwrap().workspace.is_none());
}

#[test]
fn cancelled_preparation_stops_inside_a_large_plane() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Cancel during the first chunk. One worker prevents all chunks from
    // starting at once, regardless of the machine's core count.
    let converted = AtomicUsize::new(0);
    let values = vec![1u16; CHUNK * 3];
    let result = rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap().install(|| {
        half_bytes(
            &values,
            |v| {
                converted.fetch_add(1, Ordering::Relaxed);
                v.to_le_bytes()
            },
            &|| if converted.load(Ordering::Relaxed) == 0 { Ok(()) } else { Err(()) },
        )
    });
    assert!(result.is_err());
    assert!((1..values.len()).contains(&converted.load(Ordering::Relaxed)));
}

#[test]
fn cancelled_preparation_does_not_affect_a_later_request_for_the_same_frame() {
    use std::sync::atomic::AtomicBool;

    let frame = Arc::new(VideoFrame::rgba_f32(4, 4, vec![0.5; 64]));
    let run = || PlanStep::Layers(vec![PlanLayer::new(frame.clone(), Affine::IDENTITY, 1.0, Blend::Normal)]);
    let plan = FramePlan::Composite { width: 4, height: 4, steps: vec![run(), run()] };
    assert!(prepare_cancellable(&plan, false, &AtomicBool::new(true)).is_none());
    let ready = prepare_cancellable(&plan, false, &AtomicBool::new(false)).unwrap();
    let first = ready.children[0].layers[0].as_ref().unwrap();
    let second = ready.children[1].layers[0].as_ref().unwrap();
    assert!(Arc::ptr_eq(first, second));
    assert_eq!(first.planes[0], f32_to_f16(0.5).to_le_bytes().repeat(64));
    assert_eq!(ready.bytes(), first.bytes());
}

#[test]
fn cancellable_preparation_respects_raw_planes_and_preserves_alpha() {
    use std::sync::atomic::AtomicBool;

    let codes = |code| Arc::new(vec![code; 4]);
    let frame = VideoFrame {
        width: 2,
        height: 2,
        data: PixelData::Yuv16 { planes: [codes(64), codes(512), codes(768)], chroma: Chroma::C444, bits: 10, alpha: Some(codes(256)) },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Default::default(),
    };
    let layer = PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal);
    let plan = FramePlan::Layers { width: 2, height: 2, layers: vec![layer] };
    let live = AtomicBool::new(false);
    let raw = prepare_cancellable(&plan, true, &live).unwrap();
    assert!(raw.layers[0].is_none());
    let converted = prepare_cancellable(&plan, false, &live).unwrap();
    let expected = [64, 512, 768, 256].map(|code| f32_to_f16(code as f32 / 1024.0).to_le_bytes().repeat(4));
    assert_eq!(converted.layers[0].as_ref().unwrap().planes, expected);
}

#[test]
fn repeated_pixels_share_preparation_across_layer_runs() {
    let frame = VideoFrame::rgba_f32(4, 4, vec![0.5; 64]);
    let bytes = prepare_frame(&frame).unwrap().bytes();
    let layer = |f| PlanLayer::new(Arc::new(f), Affine::IDENTITY, 1.0, Blend::Normal);
    let distinct = VideoFrame::rgba_f32(4, 4, vec![0.25; 64]);
    let steps = vec![PlanStep::Layers(vec![layer(frame.clone())]), PlanStep::Layers(vec![layer(frame), layer(distinct)])];
    let plan = FramePlan::Composite { width: 4, height: 4, steps };
    let prepared = prepare(&plan);
    assert_eq!(prepared.bytes(), bytes * 2);
    let first = prepared.children[0].layers[0].as_ref().unwrap();
    let repeated = prepared.children[1].layers[0].as_ref().unwrap();
    assert!(Arc::ptr_eq(first, repeated));
    let Some((dev, q)) = device() else { return };
    let mut gpu = GpuCompositor::new(&dev, &q);
    let lazy = gpu.render_export_rgba8_prepared(&plan, None).unwrap();
    assert_eq!(gpu.upload_hits, 1);
    let warm = gpu.render_export_rgba8_prepared(&plan, None).unwrap();
    assert_eq!(gpu.upload_hits, 4);
    let eager = GpuCompositor::new(&dev, &q).render_export_rgba8_prepared(&plan, Some(&prepared)).unwrap();
    assert_eq!(lazy, eager);
    assert_eq!(warm, eager);
}

#[test]
fn shared_luma_does_not_reuse_stale_chroma_or_alpha() {
    let Some((dev, q)) = device() else { return };
    let mut gpu = GpuCompositor::new(&dev, &q);
    let y = Arc::new(vec![128u8; 16]);
    let u = Arc::new(vec![128u8; 4]);
    let v = Arc::new(vec![128u8; 4]);
    let picture = |u, alpha| VideoFrame {
        width: 4,
        height: 4,
        data: PixelData::Yuv8 { planes: [y.clone(), u, v.clone()], chroma: Chroma::C420, alpha },
        color: filmcraft_color::ColorInfo::REC709,
        par: (1, 1),
        pts: Default::default(),
    };
    let mut render = |f| {
        let layer = PlanLayer::new(Arc::new(f), Affine::IDENTITY, 1.0, Blend::Normal);
        let plan = FramePlan::Layers { width: 4, height: 4, layers: vec![layer] };
        gpu.render_export_rgba8_prepared(&plan, None).unwrap().2
    };
    let gray = picture(u.clone(), None);
    let opaque = render(gray.clone());
    assert_eq!(render(gray), opaque);
    let blue = render(picture(Arc::new(vec![200; 4]), None));
    assert!(blue[2] > opaque[2], "Cb changed under the same luma");
    let clear = render(picture(u, Some(Arc::new(vec![0; 16]))));
    assert!(clear[0] < opaque[0], "the added mask must take effect");
    assert_eq!(gpu.upload_hits, 1);
}

#[test]
fn current_draw_keeps_every_alpha_plane_beyond_the_upload_cache() {
    let Some((device, queue)) = device() else { return };
    let mut gpu = GpuCompositor::new(&device, &queue);
    let planes = [Arc::new(vec![235; 4]), Arc::new(vec![128]), Arc::new(vec![128])];
    let layers = (0..32)
        .map(|i| {
            let frame = VideoFrame {
                width: 2,
                height: 2,
                data: PixelData::Yuv8 { planes: planes.clone(), chroma: Chroma::C420, alpha: Some(Arc::new(vec![255 - i * 4; 4])) },
                color: filmcraft_color::ColorInfo::REC709,
                par: (1, 1),
                pts: Default::default(),
            };
            PlanLayer::new(Arc::new(frame), Affine::translate(f64::from(i) * 2.0, 0.0), 1.0, Blend::Normal)
        })
        .collect();
    let plan = FramePlan::Layers { width: 64, height: 2, layers };
    let expected = execute_cpu(&plan).over_black_rgba8();
    let actual = gpu.render_export_rgba8_prepared(&plan, None).unwrap().2;
    assert!(gpu.uploads.len() < 32);
    assert_eq!(actual.len(), expected.len());
    assert!(actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2));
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

/// The rectangle straddles the graphic's left edge. Motion moves that edge inside the
/// output, so the real source boundary and the transparent margin of a tight crop both
/// matter. Compare against the original clip renderer, which never sees the GPU plan.
#[test]
fn graphic_clip_gpu_effects_match_cpu_after_motion() {
    use filmcraft_project::{ItemKind, Label, ParamValue, Project, SequenceSettings, TrackKind, find_effect, graphic::new_shape_layer};
    use filmcraft_render::{RenderOptions, plan::plan_frame, render_sequence};
    use filmcraft_time::{FrameRate, Tick, TimeRange};

    let Some((dev, q)) = device() else { return };
    let mut gpu = GpuCompositor::new(&dev, &q);
    if gpu.fx.is_none() {
        assert!(std::env::var_os("FILMCRAFT_REQUIRE_GPU").is_none(), "required GPU effect stage unavailable");
        eprintln!("no GPU effect stage on this adapter; skipping");
        return;
    }
    let rate = FrameRate::FPS_30;
    let (width, height) = (384, 256);
    let mut project = Project::new("Graphic clip effects");
    let seq = project.new_sequence("Test", SequenceSettings { width, height, frame_rate: rate, ..Default::default() }, 1, 0, None);
    let graphic = project.add_item("Rectangle", Label::Rose, ItemKind::Graphic { width, height, rate }, None);
    let mut clip = project.make_track_item(graphic, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, rate.tick_of(30)), rate).unwrap();
    clip.effects.push(new_shape_layer(0, Vec2::new(12.0, 112.0), Vec2::new(48.0, 64.0), vec![]));
    clip.effect_mut("motion").unwrap().param_mut("position").unwrap().value = ParamValue::Vec2(Vec2::new(224.0, 144.0));
    let opts = RenderOptions { scale: 0.5, ..Default::default() };
    for (id, param, value, repeat) in
        [("brightness_contrast", "brightness", 25.0, false), ("gaussian_blur", "blurriness", 12.0, false), ("gaussian_blur", "blurriness", 12.0, true)]
    {
        let mut effect = find_effect(id).unwrap().instance();
        effect.param_mut(param).unwrap().value = ParamValue::Float(value);
        if id == "gaussian_blur" {
            effect.param_mut("repeat_edge").unwrap().value = ParamValue::Bool(repeat);
        }
        let mut item = clip.clone();
        item.effects.push(effect);
        project.sequence_mut(seq).unwrap().video_tracks[0].items = vec![item];
        let cpu = render_sequence(&project, seq, Tick::ZERO, opts, &|_| None);
        assert!(cpu.get(16, 64)[3] > cpu.get(15, 64)[3], "the translated left edge should be visible");
        let plan = plan_frame(&project, seq, Tick::ZERO, opts, DeviceCaps::ALL, &|_| None);
        let FramePlan::Layers { layers, .. } = &plan else { panic!("{id} should produce a layer plan") };
        let [layer] = layers.as_slice() else { panic!("expected the graphic alone") };
        assert!(layer.fx.as_ref().is_some_and(|fx| !fx.ops.is_empty()), "{id} fell back to the CPU");
        assert!((layer.frame.width as usize) < cpu.w && (layer.frame.height as usize) < cpu.h, "{id} kept a full canvas");
        let (w, h, px) = gpu.render_export_prepared(&plan, Some(&prepare(&plan))).expect("GPU readback");
        assert_eq!((w as usize, h as usize), (cpu.w, cpu.h));
        assert_eq!(px.len(), cpu.px.len());
        for (i, (&a, &b)) in px.iter().zip(&cpu.px).enumerate() {
            assert!((a - b).abs() < 0.02, "{id} repeat={repeat}, channel {i}: GPU {a}, CPU {b}");
        }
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

#[derive(Debug)]
struct Surface(Nv12Textures);

impl filmcraft_frame::Nv12Surface for Surface {
    fn textures(&self) -> &dyn std::any::Any {
        &self.0
    }

    fn download(&self) -> Result<[Arc<Vec<u8>>; 3], String> {
        Err("The compositor must sample the resident planes".into())
    }
}

#[test]
fn linked_export_overlays_premultiplied_pixels_on_the_current_video() {
    let Some((device, queue)) = device() else { return };
    let mut gpu = GpuCompositor::new(&device, &queue);
    let input = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linked export test"),
        size: 4 * 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let pixels = [[0f32; 4], [0.5, 0., 0., 0.5], [0.25, 0., 0., 0.9999], [1., 0., 0., 1.]];
    queue.write_buffer(&input, 0, bytemuck::cast_slice(&pixels));
    for (background, channel) in [([0, 0, 255, 255], 2), ([0, 255, 0, 255], 1)] {
        let frame = VideoFrame::rgba8(4, 1, background.repeat(4));
        let layer = PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1., Blend::Normal);
        let plan = FramePlan::Layers { width: 4, height: 1, layers: vec![layer] };
        let before = gpu.readback_stats();
        assert!(gpu.prepare_linked_frame(&plan).unwrap().overlay(&input));
        assert_eq!(before, gpu.readback_stats());
        let (_, _, image) = gpu.read_accumulator().unwrap();
        // Almost opaque foreground alpha rounds to one in half precision.
        // Evaluate over in f32 first so the background still contributes.
        let samples = image.as_chunks::<4>().0;
        assert_eq!(samples.len(), pixels.len());
        assert!(samples[2][channel] > samples[3][channel]);
        assert!(samples[2][channel] < samples[1][channel]);
        for (src, pixel) in pixels.iter().zip(samples) {
            assert!((pixel[0] - src[0]).abs() < 0.002);
            assert!((pixel[channel] - (1. - src[3])).abs() < 0.002);
            assert!((pixel[3] - 1.).abs() < 0.002);
        }
    }
}

#[test]
fn linked_export_packs_the_current_video_after_an_abandoned_frame() {
    let Some((device, queue)) = device() else { return };
    let mut gpu = GpuCompositor::new(&device, &queue);
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linked export round trip"),
        size: 4 * 16,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    let plan = |pixel: [u8; 4]| {
        let frame = VideoFrame::rgba8(4, 1, pixel.repeat(4));
        let layer = PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1., Blend::Normal);
        FramePlan::Layers { width: 4, height: 1, layers: vec![layer] }
    };
    drop(gpu.prepare_linked_frame(&plan([255, 0, 0, 255])).unwrap());
    for (color, channel) in [([0, 255, 0, 255], 1), ([0, 0, 255, 255], 2)] {
        let mut frame = gpu.prepare_linked_frame(&plan(color)).unwrap();
        frame.publish(&output).expect("pack the new video");
        assert!(frame.replace(&output));
        let (_, _, image) = gpu.read_accumulator().unwrap();
        assert!(image.as_chunks::<4>().0.iter().all(|pixel| pixel[channel] > 0.99 && pixel[0] < 0.01));
    }
}

#[test]
fn linked_playback_preserves_queued_views_after_reusing_the_input() {
    let Some((device, queue)) = device() else { return };
    let mut worker = GpuCompositor::new(&device, &queue);
    let input = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("linked playback test"),
        size: 4 * 2 * 16,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    });
    let mut draw = |color: [u8; 4]| {
        let frame = VideoFrame::rgba8(4, 2, color.repeat(8));
        let PixelData::Rgba8(pixels) = &frame.data else { unreachable!() };
        let source = Arc::downgrade(pixels);
        let layer = PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal);
        let plan = FramePlan::Layers { width: 4, height: 2, layers: vec![layer] };
        let (w, h) = worker.render_linear_into(&plan, &input).unwrap();
        drop(plan);
        let view = worker.display_playback_buffer(w, h, &input).unwrap();
        assert!(source.upgrade().is_none(), "a queued view must not retain its source pixels");
        view
    };
    let red = draw([255, 0, 0, 255]);
    let blue = draw([0, 0, 255, 255]);
    worker.release_playback_frames();
    assert_eq!(worker.readback_stats(), (0, 0));
    // Validate only after both submissions and retirement of the worker targets.
    let first = thumbnail_rgba(&device, &queue, &red, 4, 2).unwrap();
    let second = thumbnail_rgba(&device, &queue, &blue, 4, 2).unwrap();
    assert!(first.as_chunks::<4>().0.iter().all(|p| p[0] > p[2]));
    assert!(second.as_chunks::<4>().0.iter().all(|p| p[2] > p[0]));
}

#[test]
fn playback_worker_preserves_held_frames_without_pinning_decoder_surfaces() {
    let Some((device, queue)) = device() else { return };
    let mut monitor = GpuCompositor::new(&device, &queue);
    let mut worker = monitor.playback_worker();
    let mut draw = |luma, blend| {
        let surface = Arc::new(Surface(Nv12Textures {
            device: device.clone(),
            y: monitor.plane_texture(4, 2, wgpu::TextureFormat::R8Unorm, &[luma; 8], 1),
            uv: monitor.plane_texture(2, 1, wgpu::TextureFormat::Rg8Unorm, &[128; 4], 2),
        }));
        let source = Arc::downgrade(&surface);
        let frame =
            VideoFrame { width: 4, height: 2, data: PixelData::Nv12(surface), color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts: Default::default() };
        let plan = FramePlan::Layers { width: 4, height: 2, layers: vec![PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, blend)] };
        let output = worker.composite_playback(&plan, &prepare(&plan));
        assert_eq!(worker.backdrop.is_some(), blend.reads_destination(), "a plain shot should release the previous blend's canvas");
        drop(plan);
        assert!(source.upgrade().is_none(), "retaining the output must not pin the source");
        output
    };
    let (dark, (w, h)) = draw(32, Blend::Multiply);
    let (light, size) = draw(210, Blend::Normal);
    assert_eq!(size, (w, h));
    worker.release_playback_frames();
    assert_eq!(worker.readback_stats(), (0, 0));
    assert_eq!(worker.resident_layers, 2);
    assert_eq!(monitor.resident_layers, 0);
    // Both frames have been submitted before the first validation read.
    let a = thumbnail_rgba(&device, &queue, &dark, w, h).unwrap();
    let b = thumbnail_rgba(&device, &queue, &light, w, h).unwrap();
    assert!(a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).all(|(a, b)| a[0] < b[0]));
    let totals = monitor.preview_timing_counters();
    if !totals.is_empty() {
        assert!(totals.iter().any(|&(key, n)| key == "previewTimestampBytes" && n > 0));
    }
}

#[test]
fn resident_nv12_reuses_views_across_cpu_recovery_wrappers() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&device, &queue);
    let frame = |comp: &mut GpuCompositor, luma| {
        let surface = Arc::new(Surface(Nv12Textures {
            device: device.clone(),
            y: comp.plane_texture(4, 2, wgpu::TextureFormat::R8Unorm, &[luma; 8], 1),
            uv: comp.plane_texture(2, 1, wgpu::TextureFormat::Rg8Unorm, &[128; 4], 2),
        }));
        VideoFrame { width: 4, height: 2, data: PixelData::Nv12(surface), color: filmcraft_color::ColorInfo::REC709, par: (1, 1), pts: Default::default() }
    };
    let draw = |comp: &mut GpuCompositor, frame: VideoFrame| {
        let plan = FramePlan::Layers { width: 4, height: 2, layers: vec![PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal)] };
        comp.render_export_rgba8_prepared(&plan, None).expect("GPU draw of resident picture").2
    };
    let weak = |frame: &VideoFrame| {
        let PixelData::Nv12(surface) = &frame.data else { unreachable!() };
        Arc::downgrade(surface)
    };
    let recover = |_: &str| -> Result<VideoFrame, String> { panic!("resident planes should be sampled directly") };
    let dark = frame(&mut comp, 32);
    let owner = weak(&dark);
    let first = dark.clone().with_cpu_recovery(recover);
    let wrapper = weak(&first);
    let pixels = draw(&mut comp, first);
    assert!(wrapper.upgrade().is_none(), "cached views must not pin per-request fallback state");
    let hits = comp.upload_hits;
    assert_eq!(draw(&mut comp, dark.with_cpu_recovery(recover).with_cpu_recovery(recover)), pixels);
    assert!(comp.upload_hits > hits, "a second plan should reuse the same decoder surface");
    assert!(owner.upgrade().is_some(), "the cache key must keep its owner alive");
    let light = frame(&mut comp, 210);
    assert_ne!(draw(&mut comp, light.with_cpu_recovery(recover)), pixels);
    comp.release_playback_frames();
    assert!(owner.upgrade().is_none());
}

#[test]
fn resident_nv12_matches_planar_yuv_colors() {
    let Some((device, queue)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&device, &queue);
    let y = [32, 96, 155, 210, 210, 155, 96, 32];
    let u = [83, 169];
    let v = [179, 91];
    let nv12 = [u[0], v[0], u[1], v[1]];
    let surface = Arc::new(Surface(Nv12Textures {
        device: device.clone(),
        y: comp.plane_texture(4, 2, wgpu::TextureFormat::R8Unorm, &y, 1),
        uv: comp.plane_texture(2, 1, wgpu::TextureFormat::Rg8Unorm, &nv12, 2),
    }));
    for range in [Range::Limited, Range::Full] {
        let draw = |comp: &mut GpuCompositor, data| {
            let frame = VideoFrame {
                width: 4,
                height: 2,
                data,
                color: filmcraft_color::ColorInfo { range, ..filmcraft_color::ColorInfo::REC709 },
                par: (1, 1),
                pts: Default::default(),
            };
            let plan = FramePlan::Layers { width: 4, height: 2, layers: vec![PlanLayer::new(Arc::new(frame), Affine::IDENTITY, 1.0, Blend::Normal)] };
            comp.render_export_rgba8_prepared(&plan, None).expect("GPU color comparison").2
        };
        let resident = draw(&mut comp, PixelData::Nv12(surface.clone()));
        let planar =
            draw(&mut comp, PixelData::Yuv8 { planes: [Arc::new(y.to_vec()), Arc::new(u.to_vec()), Arc::new(v.to_vec())], chroma: Chroma::C420, alpha: None });
        assert_eq!(resident, planar, "NV12 and planar YUV should render the same colors in {range:?} range");
    }
    // the second draw reuses the first one's cached views and still counts as a resident layer
    assert_eq!(comp.resident_layers, 2);

    // Only drawn layers count: one run layer, one destination-reading layer on the output and one
    // off it (its quad touches no pixel, so it is skipped), all of the same resident picture
    let layer = |blend, matrix| {
        let frame = VideoFrame {
            width: 4,
            height: 2,
            data: PixelData::Nv12(surface.clone()),
            color: filmcraft_color::ColorInfo::REC709,
            par: (1, 1),
            pts: Default::default(),
        };
        PlanLayer::new(Arc::new(frame), matrix, 1.0, blend)
    };
    let layers =
        vec![layer(Blend::Normal, Affine::IDENTITY), layer(Blend::Multiply, Affine::translate(100.0, 100.0)), layer(Blend::Multiply, Affine::IDENTITY)];
    comp.render_export_rgba8_prepared(&FramePlan::Layers { width: 4, height: 2, layers }, None).expect("GPU draw of the resident layers");
    assert_eq!(comp.resident_layers, 4, "the layer off the output is not counted");
}
