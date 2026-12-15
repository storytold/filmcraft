//! CPU math, uniform encoding, allocation cache, and real-GPU readback tests for
//! [`crate::hdr_present`] and [`crate::GpuCompositor::composite_prepared_linear`].

use std::sync::Arc;

use filmcraft_color::spaces::{Gamut, gamut_matrix, to_f32};
use filmcraft_frame::VideoFrame;
use filmcraft_geom::Affine;
use filmcraft_render::Blend;
use filmcraft_render::plan::{FramePlan, PlanLayer};

use crate::blend_tests::device;
use crate::hdr_present::{HdrImageTexture, HdrPresentMode, HdrPresentParams, HdrPresentPipeline, IDENTITY_GAMUT};
use crate::{GpuCompositor, f16_to_f32, prepare};

/// CPU oracle matching `hdr_present.wgsl`'s `sanitize_channel`, 3×3 gamut matrix, and `roll_off_hdr`.
fn ref_sanitize(v: f32) -> f32 {
    if !v.is_finite() || v.abs() > 65504.0 { 0.0 } else { v }
}

fn ref_roll_off_hdr(c: [f32; 3], headroom: f32) -> [f32; 3] {
    if !headroom.is_finite() || headroom <= 0.0 {
        return c;
    }
    let m = c[0].max(c[1]).max(c[2]);
    if m <= 0.0 {
        return c;
    }
    let k = (headroom * 0.8).max(1.0).min(headroom);
    if m <= k {
        return c;
    }
    let m_out = if headroom <= k {
        headroom
    } else {
        let t = (m - k) / (headroom - k);
        k + (headroom - k) * (t / (1.0 + t))
    };
    let s = m_out / m;
    c.map(|v| v * s)
}

fn ref_wide_gamut_sdr_clip(c: [f32; 3]) -> [f32; 3] {
    let to_2020 = to_f32(&gamut_matrix(Gamut::Bt709, Gamut::Bt2020));
    let to_709 = to_f32(&gamut_matrix(Gamut::Bt2020, Gamut::Bt709));
    let bt2020 = filmcraft_color::spaces::apply3(&to_2020, c).map(|v| v.clamp(0.0, 1.0));
    filmcraft_color::spaces::apply3(&to_709, bt2020)
}

fn ref_present_pixel(rgba: [f32; 4], params: &HdrPresentParams) -> [f32; 4] {
    let s = [ref_sanitize(rgba[0]), ref_sanitize(rgba[1]), ref_sanitize(rgba[2])];
    let a = ref_sanitize(rgba[3]).clamp(0.0, 1.0);
    let g = params.gamut_matrix;
    let c =
        [g[0][0] * s[0] + g[0][1] * s[1] + g[0][2] * s[2], g[1][0] * s[0] + g[1][1] * s[1] + g[1][2] * s[2], g[2][0] * s[0] + g[2][1] * s[1] + g[2][2] * s[2]];
    let c = match params.mode {
        HdrPresentMode::HdrRollOff => ref_roll_off_hdr(c, params.headroom),
        HdrPresentMode::SdrClip => c.map(|v| v.clamp(0.0, 1.0)),
        HdrPresentMode::WideGamutSdrClip => ref_wide_gamut_sdr_clip(c),
    };
    [c[0], c[1], c[2], if params.opaque { 1.0 } else { a }]
}

struct TargetDesc {
    size: (u32, u32),
    clear: wgpu::Color,
    viewport: Option<[u32; 4]>,
}

fn render_and_read_rgba16f(
    ctx: (&wgpu::Device, &wgpu::Queue),
    pipeline: &HdrPresentPipeline,
    source_view: &wgpu::TextureView,
    params: &HdrPresentParams,
    target: TargetDesc,
) -> Vec<f32> {
    let (dev, q) = ctx;
    let (w, h) = target.size;
    let tex = dev.create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-present-test-target"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut ubuf = None;
    let bg = pipeline.prepare_draw(dev, q, source_view, params, &mut ubuf);
    let row = (w * 8).div_ceil(256) * 256;
    let staging = dev.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hdr-present-test-readback"),
        size: u64::from(row * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("hdr-present-test") });
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hdr-present-test-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(target.clear), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some([vx, vy, vw, vh]) = target.viewport {
            pass.set_viewport(vx as f32, vy as f32, vw as f32, vh as f32, 0.0, 1.0);
            pass.set_scissor_rect(vx, vy, vw, vh);
        }
        pipeline.paint(&mut pass, &bg);
    }
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    q.submit([enc.finish()]);
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _ = dev.poll(wgpu::PollType::wait_indefinitely());
    let data = slice.get_mapped_range().expect("mapped readback");
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let start = (y * row) as usize;
        let end = start + (w * 8) as usize;
        for chunk in data[start..end].as_chunks::<2>().0 {
            out.push(f16_to_f32(u16::from_le_bytes(*chunk)));
        }
    }
    drop(data);
    staging.unmap();
    out
}

fn assert_rgba_close(actual: &[f32], expected: [f32; 4], tol: f32, label: &str) {
    assert_eq!(actual.len(), 4, "{label}: expected 4 channels");
    for ch in 0..4 {
        assert!(actual[ch].is_finite(), "{label} ch{ch}: non-finite {}", actual[ch]);
        assert!((actual[ch] - expected[ch]).abs() <= tol, "{label} ch{ch}: got {} != expected {} (tol {tol})", actual[ch], expected[ch]);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn hdr_present_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<HdrPresentPipeline>();
    assert_send_sync::<HdrPresentParams>();
    assert_send_sync::<HdrImageTexture>();
}

#[test]
fn ref_roll_off_hdr_invariants() {
    // SDR reference white 1.0 passes through unchanged for every headroom >= 1.0.
    for h in [1.0f32, 1.1, 1.4285715, 2.5, 4.0, 10.0] {
        assert_eq!(ref_roll_off_hdr([1.0, 1.0, 1.0], h), [1.0, 1.0, 1.0], "headroom={h}");
    }
    // Headroom <= 0 disables roll-off.
    assert_eq!(ref_roll_off_hdr([5.0, -0.3, 0.2], 0.0), [5.0, -0.3, 0.2]);
    assert_eq!(ref_roll_off_hdr([5.0, -0.3, 0.2], -1.0), [5.0, -0.3, 0.2]);
    // Monotonicity and upper bound <= headroom for h = 4.0 (knee = 3.2).
    let mut prev = 0.0f32;
    for step in 0..=100 {
        let v = step as f32 * 0.2;
        let out = ref_roll_off_hdr([v, v, v], 4.0)[0];
        assert!(out >= prev && out <= 4.0, "v={v} out={out} prev={prev}");
        prev = out;
    }
    // Exact check at v = 4.0, headroom = 4.0: k = 3.2, t = 1.0 -> 3.6.
    assert!((ref_roll_off_hdr([4.0, 4.0, 4.0], 4.0)[0] - 3.6).abs() < 1e-6);
    // Wide-gamut negative channel and hue ratios preserved.
    let wg = ref_roll_off_hdr([2.0, -0.2, 0.1], 1.4286);
    assert!(wg[0] > 1.1428 && wg[0] <= 1.4286 && wg[1] < 0.0);
    assert!((wg[1] / wg[0] - (-0.1)).abs() < 1e-6);
    assert!((wg[2] / wg[0] - 0.05).abs() < 1e-6);
    // Gamut-converted values above f16 max (65504) still roll off toward headroom rather than zeroing.
    let huge = ref_roll_off_hdr([108_768.0, -8_158.0, -1_189.0], 4.0);
    assert!(huge[0] > 3.99 && huge[0] <= 4.0, "post-matrix value > 65504 must roll off toward 4.0, got {huge:?}");
    assert!(huge[1] < 0.0 && huge[2] < 0.0, "post-matrix negative channels must survive roll-off: {huge:?}");
}

#[test]
fn hdr_present_gpu_sdr_white_and_hdr_highlights_and_wide_gamut() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    assert_eq!(pipeline.target_format(), wgpu::TextureFormat::Rgba16Float);

    // 4×1 source: [0] SDR white 1.0, [1] HDR 2.0, [2] HDR 4.0, [3] wide-gamut scRGB [2.0, -0.2, 0.1]
    let pixels: [f32; 16] = [1.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 1.0, 4.0, 4.0, 4.0, 1.0, 2.0, -0.2, 0.1, 1.0];
    let mut upload = HdrImageTexture::new();
    let src_view = upload.upload(&dev, &q, 4, 1, &pixels).expect("upload 4x1");

    // 1. 1.43x headroom (1.4286): SDR white stays exact 1.0 with alpha 1.0; wide-gamut preserves negative chroma & hue.
    let params_143 = HdrPresentParams::scrgb([0.0, 0.0, 4.0, 1.0], 1.4286, true);
    let out_143 =
        render_and_read_rgba16f((&dev, &q), &pipeline, &src_view, &params_143, TargetDesc { size: (4, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    assert_rgba_close(&out_143[0..4], [1.0, 1.0, 1.0, 1.0], 1e-3, "1.43x headroom SDR white");
    let exp_wg = ref_present_pixel([2.0, -0.2, 0.1, 1.0], &params_143);
    assert_rgba_close(&out_143[12..16], exp_wg, 2e-3, "1.43x headroom wide-gamut");
    assert!(out_143[13] < -0.05, "negative scRGB green channel must survive roll-off, got {}", out_143[13]);
    assert!((out_143[13] / out_143[12] - (-0.1)).abs() < 2e-3, "G/R hue ratio drifted: {}", out_143[13] / out_143[12]);
    assert!((out_143[14] / out_143[12] - 0.05).abs() < 2e-3, "B/R hue ratio drifted: {}", out_143[14] / out_143[12]);

    // 2. headroom = 4.0 (knee = 3.2): SDR white = 1.0, HDR 2.0 untouched, HDR 4.0 rolls off to ~3.6 (> 3.2 and <= 4.0 — no [0,1] clamp!).
    let params_4x = HdrPresentParams::scrgb([0.0, 0.0, 4.0, 1.0], 4.0, true);
    let out_4x =
        render_and_read_rgba16f((&dev, &q), &pipeline, &src_view, &params_4x, TargetDesc { size: (4, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    assert_rgba_close(&out_4x[0..4], [1.0, 1.0, 1.0, 1.0], 1e-3, "4x SDR white");
    assert_rgba_close(&out_4x[4..8], [2.0, 2.0, 2.0, 1.0], 2e-3, "4x HDR 2.0 below knee");
    assert!(out_4x[8] > 3.2 && out_4x[8] <= 4.0, "4x HDR 4.0 must survive above knee without SDR clamp, got {}", out_4x[8]);
    assert_rgba_close(&out_4x[8..12], [3.6, 3.6, 3.6, 1.0], 5e-3, "4x HDR 4.0 roll-off");
    assert_rgba_close(&out_4x[12..16], [2.0, -0.2, 0.1, 1.0], 2e-3, "4x wide-gamut below knee");

    // 3. headroom <= 0.0 disables roll-off completely (4.0 passes straight through unclamped).
    let params_off = HdrPresentParams::scrgb([0.0, 0.0, 4.0, 1.0], 0.0, true);
    let out_off =
        render_and_read_rgba16f((&dev, &q), &pipeline, &src_view, &params_off, TargetDesc { size: (4, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    assert_rgba_close(&out_off[8..12], [4.0, 4.0, 4.0, 1.0], 2e-3, "roll-off disabled HDR 4.0");
}

#[test]
fn hdr_present_gpu_gamut_matrix_alpha_and_non_finite_sanitization() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    let mut upload = HdrImageTexture::new();

    // BT.2020 -> BT.709 gamut matrix on pure BT.2020 red [1.0, 0.0, 0.0]: produces R > 1.0 and negative G/B in scRGB!
    let bt2020_to_709 = to_f32(&gamut_matrix(Gamut::Bt2020, Gamut::Bt709));
    let red_view = upload.upload(&dev, &q, 1, 1, &[1.0, 0.0, 0.0, 1.0]).expect("upload 1x1");
    let params_gamut =
        HdrPresentParams { gamut_matrix: bt2020_to_709, headroom: 4.0, rect_px: [0.0, 0.0, 1.0, 1.0], opaque: true, mode: HdrPresentMode::HdrRollOff };
    let out_gamut =
        render_and_read_rgba16f((&dev, &q), &pipeline, &red_view, &params_gamut, TargetDesc { size: (1, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    let exp_gamut = ref_present_pixel([1.0, 0.0, 0.0, 1.0], &params_gamut);
    assert!(out_gamut[0] > 1.5 && out_gamut[1] < -0.1, "BT.2020 red in scRGB must exceed 1.0 with negative green: {out_gamut:?}");
    assert_rgba_close(&out_gamut, exp_gamut, 5e-3, "BT.2020->BT.709 gamut");

    // Extreme BT.2020 red at f16 max (65504) exceeds 65504 after gamut conversion (~108,768);
    // shader sanitizes only at input, so it rolls off toward headroom 4.0 instead of zeroing.
    let max_red_view = upload.upload(&dev, &q, 1, 1, &[65_504.0, 0.0, 0.0, 1.0]).expect("upload 65504");
    let out_max_red = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &max_red_view,
        &params_gamut,
        TargetDesc { size: (1, 1), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    let exp_max_red = ref_present_pixel([65_504.0, 0.0, 0.0, 1.0], &params_gamut);
    assert!(out_max_red[0] > 3.9 && out_max_red[0] <= 4.01, "f16-max BT.2020 red must roll off toward 4.0, got {out_max_red:?}");
    assert_rgba_close(&out_max_red, exp_max_red, 5e-2, "BT.2020->BT.709 f16-max gamut");

    // Premultiplied alpha: opaque=false blends over background; opaque=true overwrites with alpha=1.0.
    let semi_view = upload.upload(&dev, &q, 1, 1, &[0.8, 0.2, 0.0, 0.5]).expect("upload semi");
    let bg = wgpu::Color { r: 0.2, g: 0.4, b: 0.6, a: 1.0 };
    let out_trans = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &semi_view,
        &HdrPresentParams::scrgb([0.0, 0.0, 1.0, 1.0], 4.0, false),
        TargetDesc { size: (1, 1), clear: bg, viewport: None },
    );
    assert_rgba_close(&out_trans, [0.9, 0.4, 0.3, 1.0], 2e-3, "transparent blend over checkerboard");
    let out_opaque = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &semi_view,
        &HdrPresentParams::scrgb([0.0, 0.0, 1.0, 1.0], 4.0, true),
        TargetDesc { size: (1, 1), clear: bg, viewport: None },
    );
    assert_rgba_close(&out_opaque, [0.8, 0.2, 0.0, 1.0], 2e-3, "opaque overwrite");

    // Non-finite inputs (NaN, +Inf, -Inf) sanitize to 0.0 without contaminating HDR output.
    let bad_view = upload.upload(&dev, &q, 1, 1, &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN]).expect("upload non-finite");
    let out_bad = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &bad_view,
        &HdrPresentParams::scrgb([0.0, 0.0, 1.0, 1.0], 4.0, true),
        TargetDesc { size: (1, 1), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out_bad, [0.0, 0.0, 0.0, 1.0], 1e-5, "non-finite sanitization");
}

#[test]
fn hdr_present_gpu_clipped_viewport_uv_mapping() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    // 8×8 source where each texel encodes its exact (x, y) coordinates in linear HDR R/G and 2.5 in B.
    let (sw, sh) = (8u32, 8u32);
    let mut src = Vec::with_capacity((sw * sh * 4) as usize);
    for y in 0..sh {
        for x in 0..sw {
            src.extend_from_slice(&[x as f32 * 0.5, y as f32 * 0.5, 2.5, 1.0]);
        }
    }
    let mut upload = HdrImageTexture::new();
    let src_view = upload.upload(&dev, &q, sw, sh, &src).expect("upload 8x8");

    // Case A: rect extends past negative target edges (scrolled/zoomed past top-left of viewport).
    // rect_px = [-2, -1, 8, 8] drawn to 4×4 target -> target (px, py) lands on source texel (px + 2, py + 1).
    let params_a = HdrPresentParams::scrgb([-2.0, -1.0, 8.0, 8.0], 0.0, true);
    let out_a =
        render_and_read_rgba16f((&dev, &q), &pipeline, &src_view, &params_a, TargetDesc { size: (4, 4), clear: wgpu::Color::TRANSPARENT, viewport: None });
    for py in 0..4u32 {
        for px in 0..4u32 {
            let idx = ((py * 4 + px) * 4) as usize;
            let expected = [(px + 2) as f32 * 0.5, (py + 1) as f32 * 0.5, 2.5, 1.0];
            assert_rgba_close(&out_a[idx..idx + 4], expected, 2e-3, &format!("clipped edge ({px},{py})"));
        }
    }

    // Case B: offset monitor viewport + scissor inside a larger target (10..14, 20..24 inside 32×32)
    // with unclipped rect [8, 18, 8, 8] extending 2 px outside every edge.
    let params_b = HdrPresentParams::scrgb([8.0, 18.0, 8.0, 8.0], 0.0, true);
    let out_b = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &src_view,
        &params_b,
        TargetDesc { size: (32, 32), clear: wgpu::Color::TRANSPARENT, viewport: Some([10, 20, 4, 4]) },
    );
    for py in 20..24u32 {
        for px in 10..14u32 {
            let idx = ((py * 32 + px) * 4) as usize;
            let expected = [(px - 8) as f32 * 0.5, (py - 18) as f32 * 0.5, 2.5, 1.0];
            assert_rgba_close(&out_b[idx..idx + 4], expected, 2e-3, &format!("viewport+scissor ({px},{py})"));
        }
    }
    // Pixels outside the clipped monitor viewport must stay untouched (0.0).
    assert_rgba_close(&out_b[0..4], [0.0, 0.0, 0.0, 0.0], 1e-6, "outside scissor (0,0)");
    let outside_idx = ((19 * 32 + 10) * 4) as usize;
    assert_rgba_close(&out_b[outside_idx..outside_idx + 4], [0.0, 0.0, 0.0, 0.0], 1e-6, "above scissor");
}

#[test]
fn composite_prepared_linear_preserves_hdr_while_sdr_output_stays_unchanged() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&dev, &q);
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);

    // 4×2 RgbaF32 HDR layer with highlights > 1.0 and wide-gamut negative green.
    let (w, h) = (4u32, 2u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    let swatches: [[f32; 4]; 4] = [
        [0.5, 0.5, 0.5, 1.0],  // mid-gray
        [1.0, 1.0, 1.0, 1.0],  // SDR white
        [3.0, 2.5, 1.5, 1.0],  // HDR highlight > 1.0
        [2.0, -0.2, 0.1, 1.0], // wide-gamut scRGB
    ];
    for _y in 0..h {
        for s in &swatches {
            px.extend_from_slice(s);
        }
    }
    let frame = Arc::new(VideoFrame::rgba_f32(w, h, px));
    let plan = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
    let prep = prepare(&plan);

    // Linear path preserves > 1.0 and negative scRGB values end-to-end through HdrPresentPipeline,
    // without allocating the SDR `output` resolve target.
    let (linear_view, dims) = comp.composite_prepared_linear(&plan, Some(&prep));
    assert_eq!(dims, (w, h));
    assert!(comp.read_output().is_none(), "linear HDR path must not allocate the SDR output target");
    let presented = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &linear_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    for (x, expected) in swatches.iter().enumerate() {
        assert_rgba_close(&presented[x * 4..(x + 1) * 4], *expected, 3e-3, &format!("linear swatch {x}"));
    }

    // SDR path (`composite_prepared`) still produces exact clamped sRGB Rgba8Unorm output.
    let (_, sdr_dims) = comp.composite_prepared(&plan, Some(&prep));
    assert_eq!(sdr_dims, (w, h));
    let (rw, rh, sdr_bytes) = comp.read_output().expect("SDR readback");
    assert_eq!((rw, rh), (w, h));
    // Swatch 0 (0.5 linear -> ~188 sRGB), Swatch 1 & 2 (1.0 and 3.0 both clamp to 255), Swatch 3 (2.0 -> 255, -0.2 -> 0).
    assert!((i32::from(sdr_bytes[0]) - 188).abs() <= 1, "mid-gray sRGB: {}", sdr_bytes[0]);
    assert_eq!(&sdr_bytes[4..8], &[255, 255, 255, 255], "SDR white");
    assert_eq!(&sdr_bytes[8..12], &[255, 255, 255, 255], "HDR highlight clamped in SDR path");
    assert_eq!(sdr_bytes[12], 255, "wide-gamut R clamped in SDR path");
    assert_eq!(sdr_bytes[13], 0, "negative G clamped to 0 in SDR path");
}

#[test]
fn hdr_image_texture_uploads_and_reuses_matching_size() {
    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    let mut cache = HdrImageTexture::new();
    assert_eq!(cache.size(), None);
    assert_eq!(cache.allocations(), 0);

    // Invalid inputs return None without allocating.
    assert!(cache.upload(&dev, &q, 0, 2, &[]).is_none());
    assert!(cache.upload(&dev, &q, 2, 0, &[]).is_none());
    assert!(cache.upload(&dev, &q, 2, 2, &[1.0; 4]).is_none());
    assert_eq!(cache.allocations(), 0);

    // First upload allocates once.
    let first = [1.5f32, 0.5, 0.25, 1.0].repeat(4);
    let view1 = cache.upload(&dev, &q, 2, 2, &first).expect("first 2x2 upload");
    assert_eq!(cache.size(), Some((2, 2)));
    assert_eq!(cache.allocations(), 1);
    let out1 = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &view1,
        &HdrPresentParams::scrgb([0.0, 0.0, 2.0, 2.0], 0.0, true),
        TargetDesc { size: (2, 2), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out1[0..4], [1.5, 0.5, 0.25, 1.0], 2e-3, "first upload texel");

    // Second upload at same dimensions reuses allocation and updates contents.
    let second = [3.25f32, -0.1, 2.0, 1.0].repeat(4);
    let view2 = cache.upload(&dev, &q, 2, 2, &second).expect("reused 2x2 upload");
    assert_eq!(cache.allocations(), 1, "matching (w, h) must reuse GPU texture");
    let out2 = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &view2,
        &HdrPresentParams::scrgb([0.0, 0.0, 2.0, 2.0], 0.0, true),
        TargetDesc { size: (2, 2), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out2[0..4], [3.25, -0.1, 2.0, 1.0], 3e-3, "updated texel in reused texture");

    // Different dimensions trigger a fresh allocation.
    let resized = [2.0f32, 2.0, 2.0, 1.0].repeat(6);
    assert!(cache.upload(&dev, &q, 3, 2, &resized).is_some());
    assert_eq!(cache.size(), Some((3, 2)));
    assert_eq!(cache.allocations(), 2);

    cache.clear();
    assert_eq!(cache.size(), None);
    assert!(cache.view().is_none());
}

#[cfg(windows)]
#[test]
fn hdr_present_shader_compiles_and_renders_on_dx12_fxc() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        backend_options: wgpu::BackendOptions {
            dx12: wgpu::Dx12BackendOptions { shader_compiler: wgpu::Dx12Compiler::Fxc, ..Default::default() },
            ..Default::default()
        },
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
        eprintln!("no DX12 adapter; skipping FXC check");
        return;
    };
    let info = adapter.get_info();
    eprintln!("DX12 FXC test adapter: {} ({:?}, {:?})", info.name, info.backend, info.device_type);
    let Ok((dev, q)) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) else {
        eprintln!("DX12 device creation failed; skipping FXC check");
        return;
    };
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    let mut upload = HdrImageTexture::new();
    let src_view = upload.upload(&dev, &q, 2, 1, &[1.0, 1.0, 1.0, 1.0, 4.0, -0.2, 0.1, 1.0]).expect("DX12 FXC upload");
    let params = HdrPresentParams::scrgb([0.0, 0.0, 2.0, 1.0], 4.0, true);
    let out = render_and_read_rgba16f((&dev, &q), &pipeline, &src_view, &params, TargetDesc { size: (2, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    assert_rgba_close(&out[0..4], [1.0, 1.0, 1.0, 1.0], 1e-3, "DX12 FXC SDR white");
    let exp_hdr = ref_present_pixel([4.0, -0.2, 0.1, 1.0], &params);
    assert_rgba_close(&out[4..8], exp_hdr, 5e-3, "DX12 FXC HDR roll-off");

    // Also exercise WideGamutSdrClip on DX12 FXC: BT.2020 green keeps negative R/B and >1 G,
    // while overbright neutral white caps at 1.0.
    let bt2020_green_scrgb = filmcraft_color::spaces::apply3(&to_f32(&gamut_matrix(Gamut::Bt2020, Gamut::Bt709)), [0.0, 1.0, 0.0]);
    let wide_view = upload
        .upload(&dev, &q, 2, 1, &[bt2020_green_scrgb[0], bt2020_green_scrgb[1], bt2020_green_scrgb[2], 1.0, 2.5, 2.5, 2.5, 1.0])
        .expect("DX12 FXC wide upload");
    let wide_params = HdrPresentParams::wide_gamut_sdr_scrgb([0.0, 0.0, 2.0, 1.0], true);
    let wide_out =
        render_and_read_rgba16f((&dev, &q), &pipeline, &wide_view, &wide_params, TargetDesc { size: (2, 1), clear: wgpu::Color::TRANSPARENT, viewport: None });
    assert_rgba_close(&wide_out[0..4], [bt2020_green_scrgb[0], bt2020_green_scrgb[1], bt2020_green_scrgb[2], 1.0], 3e-3, "DX12 FXC BT.2020 green");
    assert_rgba_close(&wide_out[4..8], [1.0, 1.0, 1.0, 1.0], 2e-3, "DX12 FXC wide-gamut SDR white cap");
}

#[test]
fn hdr_present_params_default_is_identity_opaque() {
    use filmcraft_color::DisplayContent;

    let p = HdrPresentParams::default();
    assert_eq!(p.gamut_matrix, IDENTITY_GAMUT);
    assert_eq!(p.headroom, 0.0);
    assert!(p.opaque);
    assert_eq!(p.mode, HdrPresentMode::HdrRollOff);

    let sdr = HdrPresentParams::for_content(DisplayContent::Sdr, [0.0, 0.0, 10.0, 10.0], 4.0, true);
    assert_eq!(sdr.mode, HdrPresentMode::SdrClip);
    assert_eq!(ref_present_pixel([2.5, 1.25, 0.5, 1.0], &sdr), [1.0, 1.0, 0.5, 1.0]);
    assert_eq!(ref_present_pixel([2.0, -0.2, 0.1, 1.0], &sdr), [1.0, 0.0, 0.1, 1.0]);

    let wide = HdrPresentParams::for_content(DisplayContent::WideGamutSdr, [0.0, 0.0, 10.0, 10.0], 4.0, true);
    assert_eq!(wide.mode, HdrPresentMode::WideGamutSdrClip);
    let p3_red = filmcraft_color::spaces::apply3(&to_f32(&gamut_matrix(Gamut::P3D65, Gamut::Bt709)), [1.0, 0.0, 0.0]);
    let p3_out = ref_present_pixel([p3_red[0], p3_red[1], p3_red[2], 1.0], &wide);
    assert!(p3_out[0] > 1.2 && p3_out[1] < -0.03, "WideGamutSdrClip preserves P3 red primaries: {p3_out:?}");
    let overbright = ref_present_pixel([2.5, 2.5, 2.5, 1.0], &wide);
    assert_rgba_close(&overbright, [1.0, 1.0, 1.0, 1.0], 1e-4, "WideGamutSdrClip caps overbright white to SDR 1.0");

    let hdr_1 = HdrPresentParams::for_content(DisplayContent::Hdr, [0.0, 0.0, 10.0, 10.0], 1.0, true);
    assert_eq!(hdr_1.mode, HdrPresentMode::HdrRollOff);
    assert_eq!(ref_present_pixel([2.5, 1.25, 0.5, 1.0], &hdr_1), [1.0, 0.5, 0.2, 1.0]);
}

struct SolidFrameSource {
    info: filmcraft_media::MediaInfo,
    frame: Arc<VideoFrame>,
}

impl filmcraft_media::MediaSource for SolidFrameSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        Ok(Arc::clone(&self.frame))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

#[test]
fn end_to_end_pq_sequence_and_source_item_apply_single_roll_off_only() {
    use filmcraft_color::{ColorInfo, ColorPipeline, DisplayTarget, Primaries, REFERENCE_WHITE_NITS, Transfer, WorkingSpace};
    use filmcraft_media::{Generator, MediaSource, generators::GeneratorSource};
    use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
    use filmcraft_render::plan::{DeviceCaps, plan_frame};
    use filmcraft_render::{RenderOptions, SourceMap, render_item_for_display};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&dev, &q);
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);

    let (w, h) = (8u32, 8u32);
    let pq_color = ColorInfo { transfer: Transfer::Pq, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };
    // Exact 4.0× HDR reference white (812 nits) in BT.2020 linear PQ working units.
    let mut frame = VideoFrame::rgba_f32(w, h, [4.0f32, 4.0, 4.0, 1.0].repeat((w * h) as usize));
    frame.color = pq_color;
    let mut info = GeneratorSource::new(Generator::BlackVideo, w, h, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)).info().clone();
    if let Some(v) = info.video.as_mut() {
        v.color = pq_color;
    }
    let source = Arc::new(SolidFrameSource { info: info.clone(), frame: Arc::new(frame) });

    let mut project = Project::new("hdr-single-rolloff");
    let clip_item = project.add_item(
        "pq-4x",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(filmcraft_media::Generator::BlackVideo),
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let mut map = SourceMap::default();
    map.0.insert(clip_item, source);

    let seq_id = project.new_sequence(
        "pq-seq",
        SequenceSettings {
            width: w,
            height: h,
            frame_rate: FrameRate::FPS_24,
            color: ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 },
            ..Default::default()
        },
        1,
        0,
        None,
    );
    let ti = project
        .make_track_item(clip_item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(24)), FrameRate::FPS_24)
        .expect("track item");
    project.sequence_mut(seq_id).expect("seq").video_tracks[0].items.push(ti);

    // Program monitor path: plan_frame(HdrScRgb { headroom: None }) -> composite_prepared_linear -> HdrPresentPipeline.
    let opts = RenderOptions { display_target: DisplayTarget::HdrScRgb { headroom: None }, ..Default::default() };
    let plan = plan_frame(&project, seq_id, Tick::ZERO, opts, DeviceCaps::ALL, &map);
    let prep = crate::prepare_with(&plan, comp.uploads_raw_16bit());
    let (linear_view, dims) = comp.composite_prepared_linear(&plan, Some(&prep));
    assert_eq!(dims, (w, h));

    // headroom = 4.0 (knee = 3.2): single roll-off of 4.0 -> 3.600 (double roll-off would drop to 3.467).
    let out_4x = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &linear_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert!(out_4x[0] > 3.55 && out_4x[0] <= 3.65, "Program HDR single roll-off at h=4.0 must hit ~3.60 (not double-rolled 3.467), got {}", out_4x[0]);
    assert_rgba_close(&out_4x[0..4], [3.6, 3.6, 3.6, 1.0], 0.015, "Program single roll-off h=4.0");

    // headroom = 1.4286 (knee = 1.1429): single roll-off of 4.0 -> ~1.4026 (double roll-off would drop to 1.279).
    let out_143 = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &linear_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 1.4286, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert!(out_143[0] > 1.35 && out_143[0] <= 1.43, "Program HDR single roll-off at h=1.4286 must hit ~1.402 (not double-rolled 1.279), got {}", out_143[0]);
    assert_rgba_close(&out_143[0..4], [1.4026, 1.4026, 1.4026, 1.0], 0.015, "Program single roll-off h=1.4286");

    // Source monitor path: render_item_for_display(HdrScRgb { headroom: None }) -> HdrImageTexture -> HdrPresentPipeline.
    let src_img = render_item_for_display(&project, clip_item, Tick::ZERO, 1.0, DisplayTarget::HdrScRgb { headroom: None }, REFERENCE_WHITE_NITS as f32, &map)
        .expect("source HDR image");
    let mut tex = HdrImageTexture::new();
    let src_view = tex.upload(&dev, &q, src_img.w as u32, src_img.h as u32, &src_img.px).expect("upload source HDR image");
    let src_4x = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &src_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    let src_143 = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &src_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 1.4286, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert!(src_4x[0] > 3.55 && src_4x[0] <= 3.65, "Source HDR single roll-off h=4.0: {}", src_4x[0]);
    assert!(src_143[0] > 1.35 && src_143[0] <= 1.43, "Source HDR single roll-off h=1.4286: {}", src_143[0]);
}

#[test]
fn ten_bit_limited_rec709_superwhite_clamps_to_exact_sdr_white_on_hdr_display() {
    use filmcraft_color::ColorInfo;
    use filmcraft_frame::{Chroma, PixelData};
    use filmcraft_time::Tick;

    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&dev, &q);
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);

    // 10-bit 4:2:2 limited-range Rec.709 superwhite (Y10 = 1019 > 940, neutral Cb/Cr = 512).
    let (w, h) = (4u32, 4u32);
    let frame = Arc::new(VideoFrame {
        width: w,
        height: h,
        data: PixelData::Yuv16 {
            planes: [Arc::new(vec![1019u16; (w * h) as usize]), Arc::new(vec![512u16; ((w / 2) * h) as usize]), Arc::new(vec![512u16; ((w / 2) * h) as usize])],
            chroma: Chroma::C422,
            bits: 10,
            alpha: None,
        },
        color: ColorInfo::REC709,
        par: (1, 1),
        pts: Tick::ZERO,
    });
    let plan = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
    let prep = crate::prepare_with(&plan, comp.uploads_raw_16bit());
    let (linear_view, dims) = comp.composite_prepared_linear(&plan, Some(&prep));
    assert_eq!(dims, (w, h));

    // Both SDR-capped (headroom = 1.0) and wide headroom (4.0) must land on exact 1.0 white with alpha 1.0.
    for headroom in [1.0f32, 4.0] {
        let out = render_and_read_rgba16f(
            (&dev, &q),
            &pipeline,
            &linear_view,
            &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], headroom, true),
            TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
        );
        for px in out.as_chunks::<4>().0 {
            assert_rgba_close(px, [1.0, 1.0, 1.0, 1.0], 1e-3, &format!("10-bit Rec.709 superwhite headroom={headroom}"));
            assert_eq!(px[3], 1.0, "opaque alpha must be exact 1.0");
        }
    }

    // SDR working sequence with bright linear effect ([2.5, 1.25, 0.5]) and out-of-range negative
    // channel ([2.0, -0.2, 0.1]): `sdr_scrgb` clips per-channel to 0..=1 matching SDR Rec.709
    // monitors/exports (`[1.0, 1.0, 0.5]` and `[1.0, 0.0, 0.1]`), while HDR `scrgb` keeps
    // hue-preserving `roll_off_hdr` (`[1.0, 0.5, 0.2]` at headroom 1.0, smooth roll-off at > 1.0).
    let bright_frame = Arc::new(VideoFrame::rgba_f32(w, h, [2.5f32, 1.25, 0.5, 1.0].repeat((w * h) as usize)));
    let bright_plan =
        FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(bright_frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
    let bright_prep = prepare(&bright_plan);
    let (bright_view, _) = comp.composite_prepared_linear(&bright_plan, Some(&bright_prep));
    let out_sdr_clip = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &bright_view,
        &HdrPresentParams::sdr_scrgb([0.0, 0.0, w as f32, h as f32], true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out_sdr_clip[0..4], [1.0, 1.0, 0.5, 1.0], 2e-3, "SDR sdr_clip must clip per-channel to [1.0, 1.0, 0.5]");
    let out_hdr_roll = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &bright_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 1.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out_hdr_roll[0..4], [1.0, 0.5, 0.2, 1.0], 2e-3, "HDR roll_off_hdr at headroom=1.0 preserves channel ratios");
    let out_hdr_4x = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &bright_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&out_hdr_4x[0..4], [2.5, 1.25, 0.5, 1.0], 3e-3, "HDR content preserves highlights below knee");

    // Negative channel clipping under sdr_clip vs preservation under HDR roll-off.
    let neg_frame = Arc::new(VideoFrame::rgba_f32(w, h, [2.0f32, -0.2, 0.1, 1.0].repeat((w * h) as usize)));
    let neg_plan = FramePlan::Layers { width: w as usize, height: h as usize, layers: vec![PlanLayer::new(neg_frame, Affine::IDENTITY, 1.0, Blend::Normal)] };
    let neg_prep = prepare(&neg_plan);
    let (neg_view, _) = comp.composite_prepared_linear(&neg_plan, Some(&neg_prep));
    let neg_sdr = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &neg_view,
        &HdrPresentParams::sdr_scrgb([0.0, 0.0, w as f32, h as f32], true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&neg_sdr[0..4], [1.0, 0.0, 0.1, 1.0], 2e-3, "SDR sdr_clip clamps negative channels to 0 and >1 to 1");
    let neg_hdr = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &neg_view,
        &HdrPresentParams::scrgb([0.0, 0.0, w as f32, h as f32], 1.4286, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert!(neg_hdr[0] > 1.1 && neg_hdr[1] < -0.05, "HDR roll-off preserves >1 and negative wide-gamut channels: {neg_hdr:?}");
}

#[test]
fn source_and_program_wide_gamut_sdr_preserve_p3_red_and_bt2020_green_through_presenter() {
    use filmcraft_color::{ColorInfo, ColorPipeline, DisplayContent, DisplayTarget, Primaries, REFERENCE_WHITE_NITS, Transfer};
    use filmcraft_media::{Generator, MediaSource, generators::GeneratorSource};
    use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
    use filmcraft_render::plan::{DeviceCaps, plan_frame};
    use filmcraft_render::{RenderOptions, SourceMap, render_item_for_display_classified};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

    let Some((dev, q)) = device() else {
        eprintln!("no GPU adapter; skipping");
        return;
    };
    let mut comp = GpuCompositor::new(&dev, &q);
    let pipeline = HdrPresentPipeline::new(&dev, wgpu::TextureFormat::Rgba16Float);
    let (w, h) = (8u32, 8u32);

    let add_solid = |project: &mut Project, map: &mut SourceMap, name: &str, rgb: [u8; 3], color: ColorInfo| {
        let mut frame = VideoFrame::rgba8(w, h, [rgb[0], rgb[1], rgb[2], 255].repeat((w * h) as usize));
        frame.color = color;
        let mut info = GeneratorSource::new(Generator::BlackVideo, w, h, FrameRate::FPS_24, Tick(TICKS_PER_SECOND)).info().clone();
        if let Some(v) = info.video.as_mut() {
            v.color = color;
        }
        let item = project.add_item(
            name,
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(Generator::BlackVideo),
                info: info.clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        map.0.insert(item, Arc::new(SolidFrameSource { info, frame: Arc::new(frame) }));
        item
    };

    let p3_color = ColorInfo { transfer: Transfer::Srgb, primaries: Primaries::P3D65, ..ColorInfo::SRGB_FULL };
    let bt2020_color = ColorInfo { transfer: Transfer::Bt709, primaries: Primaries::Bt2020, ..ColorInfo::SRGB_FULL };

    let mut project = Project::new("wide-gamut-sdr-present");
    let mut map = SourceMap::default();
    let p3_red_item = add_solid(&mut project, &mut map, "red-p3", [255, 0, 0], p3_color);
    let bt2020_green_item = add_solid(&mut project, &mut map, "green-2020", [0, 255, 0], bt2020_color);
    let rec709_red_item = add_solid(&mut project, &mut map, "red-709", [255, 0, 0], ColorInfo::SRGB_FULL);

    let target = DisplayTarget::HdrScRgb { headroom: None };
    let ref_white = REFERENCE_WHITE_NITS as f32;
    let mut tex = HdrImageTexture::new();

    // Source monitor path: P3 red -> render_item_for_display_classified -> HdrImageTexture -> HdrPresentPipeline.
    let (p3_img, p3_content) = render_item_for_display_classified(&project, p3_red_item, Tick::ZERO, 1.0, target, ref_white, &map).expect("P3 red source");
    assert_eq!(p3_content, DisplayContent::WideGamutSdr);
    let p3_view = tex.upload(&dev, &q, p3_img.w as u32, p3_img.h as u32, &p3_img.px).expect("upload P3 red");
    for headroom in [1.0f32, 4.0] {
        let p3_out = render_and_read_rgba16f(
            (&dev, &q),
            &pipeline,
            &p3_view,
            &HdrPresentParams::for_content(p3_content, [0.0, 0.0, w as f32, h as f32], headroom, true),
            TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
        );
        assert!(
            p3_out[0] > 1.20 && p3_out[1] < -0.03 && p3_out[2] < -0.01,
            "P3 red at headroom={headroom} must preserve wide-gamut scRGB instead of clamping to Rec.709 [1,0,0]: {p3_out:?}"
        );
    }

    // Source monitor path: BT.2020 green -> render_item_for_display_classified -> HdrImageTexture -> HdrPresentPipeline.
    let (g2020_img, g2020_content) =
        render_item_for_display_classified(&project, bt2020_green_item, Tick::ZERO, 1.0, target, ref_white, &map).expect("BT.2020 green source");
    assert_eq!(g2020_content, DisplayContent::WideGamutSdr);
    let g2020_view = tex.upload(&dev, &q, g2020_img.w as u32, g2020_img.h as u32, &g2020_img.px).expect("upload BT.2020 green");
    for headroom in [1.0f32, 4.0] {
        let g2020_out = render_and_read_rgba16f(
            (&dev, &q),
            &pipeline,
            &g2020_view,
            &HdrPresentParams::for_content(g2020_content, [0.0, 0.0, w as f32, h as f32], headroom, true),
            TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
        );
        assert!(
            g2020_out[0] < -0.55 && g2020_out[1] > 1.10 && g2020_out[2] < -0.09,
            "BT.2020 green at headroom={headroom} must preserve wide-gamut scRGB instead of clamping to Rec.709 [0,1,0]: {g2020_out:?}"
        );
    }

    // Ordinary Rec. 709 red classifies as Sdr and stays strictly inside [0, 1].
    let (r709_img, r709_content) =
        render_item_for_display_classified(&project, rec709_red_item, Tick::ZERO, 1.0, target, ref_white, &map).expect("Rec.709 red");
    assert_eq!(r709_content, DisplayContent::Sdr);
    let r709_view = tex.upload(&dev, &q, r709_img.w as u32, r709_img.h as u32, &r709_img.px).expect("upload Rec.709 red");
    let r709_out = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &r709_view,
        &HdrPresentParams::for_content(r709_content, [0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&r709_out[0..4], [1.0, 0.0, 0.0, 1.0], 2e-3, "Rec.709 red stays exact [1,0,0]");

    // Overbright neutral white in WideGamutSdr mode remains capped at SDR white 1.0 even on a 4.0x HDR display.
    let overbright_view = tex.upload(&dev, &q, w, h, &[2.5f32, 2.5, 2.5, 1.0].repeat((w * h) as usize)).expect("upload overbright white");
    let overbright_out = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &overbright_view,
        &HdrPresentParams::for_content(DisplayContent::WideGamutSdr, [0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert_rgba_close(&overbright_out[0..4], [1.0, 1.0, 1.0, 1.0], 2e-3, "WideGamutSdr caps neutral white at 1.0");

    // Program monitor path: Rec.709 sequence with `wide_gamut: true` containing P3 red keeps wide primaries through HdrPresentPipeline.
    let wide_pipe = ColorPipeline { wide_gamut: true, ..ColorPipeline::REC709 };
    assert_eq!(DisplayContent::from_pipeline(&wide_pipe), DisplayContent::WideGamutSdr);
    let wide_seq = project.new_sequence(
        "wide-sdr-seq",
        SequenceSettings { width: w, height: h, frame_rate: FrameRate::FPS_24, color: wide_pipe, ..Default::default() },
        1,
        0,
        None,
    );
    let ti = project
        .make_track_item(p3_red_item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, FrameRate::FPS_24.tick_of(24)), FrameRate::FPS_24)
        .expect("track item");
    project.sequence_mut(wide_seq).expect("seq").video_tracks[0].items.push(ti);
    let plan = plan_frame(&project, wide_seq, Tick::ZERO, RenderOptions { display_target: target, ..Default::default() }, DeviceCaps::ALL, &map);
    let prep = crate::prepare_with(&plan, comp.uploads_raw_16bit());
    let (prog_view, _) = comp.composite_prepared_linear(&plan, Some(&prep));
    let prog_out = render_and_read_rgba16f(
        (&dev, &q),
        &pipeline,
        &prog_view,
        &HdrPresentParams::for_content(DisplayContent::from_pipeline(&wide_pipe), [0.0, 0.0, w as f32, h as f32], 4.0, true),
        TargetDesc { size: (w, h), clear: wgpu::Color::TRANSPARENT, viewport: None },
    );
    assert!(prog_out[0] > 1.20 && prog_out[1] < -0.03, "Program wide-gamut SDR sequence preserves P3 red through presenter: {prog_out:?}");
}
