//! Sharpen, Unsharp Mask and Reduce Interlace Flicker on a new instance (hidden `reference_sharpen`
//! flag, #6379) against the same effect on an instance saved before, which keeps its old look.
//!
//! The new filters were tuned to the reference app's results under clean-room §2.3 as amended by
//! RFC-0085; only relations are asserted here, no measured values.

use filmcraft_color::{linear_to_srgb, srgb_to_linear};
use filmcraft_project::effect::REFERENCE_SHARPEN;
use filmcraft_project::{EffectInstance, ParamValue, find_effect};
use filmcraft_render::effects::{FxCtx, Soft, apply, gaussian};
use filmcraft_render::gpufx::{FxOp, Sharpen, UnsharpMask};
use filmcraft_render::image::Image;
use filmcraft_time::Tick;

fn cx(px_scale: f32) -> FxCtx<'static> {
    cx_in(px_scale, filmcraft_color::WorkingSpace::Rec709)
}

fn cx_in(px_scale: f32, working: filmcraft_color::WorkingSpace) -> FxCtx<'static> {
    FxCtx {
        t: Tick::ZERO,
        px_scale,
        mask_scale: px_scale,
        seconds: 0.0,
        timecode: "00:00:01:00",
        clip_name: "x",
        project: None,
        env: None,
        frame_rate: 24.0,
        working,
    }
}

/// A new instance (`saved` false) or one saved before the flag existed, with these parameters.
fn instance(id: &str, saved: bool, params: &[(&str, f64)]) -> EffectInstance {
    let mut e = find_effect(id).expect("effect").instance();
    assert!(e.params.contains_key(REFERENCE_SHARPEN), "a new {id} carries the flag");
    if saved {
        e.params.remove(REFERENCE_SHARPEN);
    }
    for (k, v) in params {
        e.params.get_mut(*k).expect("parameter").value = ParamValue::Float(*v);
    }
    e
}

/// Left half `dark`, right half `light` (display-encoded levels 0..1), 32 × 8.
fn step_x(dark: f32, light: f32) -> Image {
    let (w, h) = (32usize, 8usize);
    let mut img = Image::filled(w, h, [0.0, 0.0, 0.0, 1.0]);
    for y in 0..h {
        for x in 0..w {
            let v = srgb_to_linear(if x < w / 2 { dark } else { light });
            let i = (y * w + x) * 4;
            img.px[i..i + 3].copy_from_slice(&[v, v, v]);
        }
    }
    img
}

/// The same, top / bottom, 8 × 64.
fn step_y(dark: f32, light: f32) -> Image {
    let (w, h) = (8usize, 64usize);
    let mut img = Image::filled(w, h, [0.0, 0.0, 0.0, 1.0]);
    for y in 0..h {
        for x in 0..w {
            let v = srgb_to_linear(if y < h / 2 { dark } else { light });
            let i = (y * w + x) * 4;
            img.px[i..i + 3].copy_from_slice(&[v, v, v]);
        }
    }
    img
}

/// A pixel's red as a display-encoded level.
fn level(img: &Image, x: usize, y: usize) -> f32 {
    linear_to_srgb(img.get(x, y)[0])
}

fn run(mut img: Image, e: &EffectInstance, px_scale: f32) -> Image {
    apply(&mut img, e, &cx(px_scale));
    img
}

/// A public plan can bypass effect evaluation. Its kernels and gains still have the same limits.
#[test]
fn direct_plan_bounds_sharpening_and_switches_wide_kernels_to_boxes() {
    let source = step_x(0.4, 0.6);
    let unsharp = |amount, radius, threshold| UnsharpMask::new(amount, radius, threshold, 1.0, (source.w, source.h));
    let wide = unsharp(100.0, 12.0, 0.0);
    assert!(matches!(wide.parameters().0, Soft::Boxes { .. }));
    let plan = filmcraft_render::plan::LayerFx {
        size: (source.w as u32, source.h as u32),
        decimation: 1,
        turns: 0,
        ops: vec![
            FxOp::UnsharpRef { filter: wide, hdr: true },
            FxOp::UnsharpRef { filter: unsharp(f32::MAX, f32::MAX, f32::NAN), hdr: true },
            FxOp::UnsharpRef { filter: unsharp(100.0, f32::INFINITY, 0.0), hdr: true },
            FxOp::SharpenRef { filter: Sharpen::new(f32::NAN, f32::INFINITY), hdr: true },
        ],
    };
    let mut rendered = source.clone();
    for op in &plan.ops {
        assert!(op.gpu_ok());
        op.apply(&mut rendered);
    }
    assert!(rendered.px.iter().all(|v| v.is_finite()));
    assert!(level(&rendered, 16, 4) > level(&source, 16, 4));
}

/// Sharpen on a step edge: the light side overshoots by a multiple of what the saved Sharpen does
/// at the same Amount.
#[test]
fn sharpen_overshoots_several_times_more_per_unit_than_a_saved_instance() {
    let (dark, light) = (0.4, 0.6);
    let x = 16; // first pixel on the light side
    let over = |saved: bool| level(&run(step_x(dark, light), &instance("sharpen", saved, &[("amount", 10.0)]), 1.0), x, 4) - light;
    let (new, old) = (over(false), over(true));
    assert!(old > 0.0 && new > 0.0, "both overshoot: {new}, {old}");
    assert!(new > 3.0 * old, "new {new} should be several times the saved {old}");
    // the dark side undershoots the same way
    let under = level(&run(step_x(dark, light), &instance("sharpen", false, &[("amount", 10.0)]), 1.0), x - 1, 4);
    assert!(under < dark - 0.01, "{under}");
    // a flat picture stays as it is
    let flat = run(step_x(0.5, 0.5), &instance("sharpen", false, &[("amount", 500.0)]), 1.0);
    assert!((level(&flat, 3, 3) - 0.5).abs() < 1e-4);
}

/// Unsharp Mask at radius 3: next to a dark edge the saved instance's undershoot hits black, the
/// new one stays above it and dips less.
#[test]
fn unsharp_mask_undershoot_is_gentle_at_radius_3() {
    let (dark, light) = (0.2, 0.6);
    let params = [("amount", 50.0), ("radius", 3.0)];
    let x = 15; // last pixel on the dark side
    let old = level(&run(step_x(dark, light), &instance("unsharp_mask", true, &params), 1.0), x, 4);
    let new = level(&run(step_x(dark, light), &instance("unsharp_mask", false, &params), 1.0), x, 4);
    assert!(old < 1e-3, "the saved dark side runs into black: {old}");
    assert!(new > 0.05, "the new dark side is not clipped: {new}");
    assert!(new < dark, "but it does dip: {new}");
}

#[test]
fn unsharp_mask_keeps_the_border_continuous_across_the_box_cutoff() {
    let mut image = Image::filled(256, 1, [srgb_to_linear(0.4), 0.0, 0.0, 1.0]);
    image.px[0] = srgb_to_linear(0.6);
    let border = |radius| {
        let fx = instance("unsharp_mask", false, &[("amount", 100.0), ("radius", radius), ("threshold", 0.0)]);
        level(&run(image.clone(), &fx, 1.0), 0, 0)
    };
    let (taps, boxes) = (border(9.8), border(9.9));
    assert!(taps > 0.6 && (taps - boxes).abs() < 2.0 / 255.0, "edge changed from {taps} to {boxes}");
}

/// Unsharp Mask's Threshold is soft: a step below it changes nothing, one above it is sharpened
/// by its excess only.
#[test]
fn unsharp_mask_threshold_suppresses_small_differences_softly() {
    let t = 10.0; // levels
    let plain = [("amount", 100.0), ("radius", 2.0), ("threshold", 0.0)];
    let gated = [("amount", 100.0), ("radius", 2.0), ("threshold", t)];
    let small = 3.0 / 255.0; // a 3-level step, under the threshold
    let img = step_x(0.4, 0.4 + small);
    let out = run(img.clone(), &instance("unsharp_mask", false, &gated), 1.0);
    assert_eq!(out.px, img.px, "a step below the threshold is left alone");
    let moved = run(img, &instance("unsharp_mask", false, &plain), 1.0);
    assert!(moved.px != out.px, "without the threshold the same step is sharpened");

    let big = 0.2;
    let edge = |p: &[(&str, f64)]| level(&run(step_x(0.4, 0.4 + big), &instance("unsharp_mask", false, p), 1.0), 16, 4) - (0.4 + big);
    let (full, soft) = (edge(&plain), edge(&gated));
    assert!(soft > 0.0 && soft < full, "above the threshold the change is smaller, not cut off: {soft} vs {full}");
    // the excess over the threshold, not the whole difference, is what is added back
    assert!(full - soft > 0.5 * t as f32 / 255.0, "{full} {soft}");
}

/// Where the vertical edge of column 3 sits and how wide it is: the centroid and the standard
/// deviation of the step's derivative along y (rows).
fn edge_place(img: &Image) -> (f32, f32) {
    let d: Vec<f32> = (0..img.h - 1).map(|y| (img.get(3, y + 1)[0] - img.get(3, y)[0]).abs()).collect();
    let total: f32 = d.iter().sum();
    let mean = d.iter().enumerate().map(|(y, v)| y as f32 * v).sum::<f32>() / total;
    let var = d.iter().enumerate().map(|(y, v)| (y as f32 - mean).powi(2) * v).sum::<f32>() / total;
    (mean, var.sqrt())
}

/// Reduce Interlace Flicker blurs about half as far vertically as a saved instance at the same
/// Softness, and only vertically.
#[test]
fn reduce_interlace_flicker_blurs_about_half_as_far_as_a_saved_instance() {
    let width = |saved: bool| edge_place(&run(step_y(0.2, 0.7), &instance("reduce_interlace_flicker", saved, &[("softness", 4.0)]), 1.0)).1;
    let (new, old) = (width(false), width(true));
    assert!(new > 0.0 && old > 0.0);
    let ratio = new / old;
    assert!((0.3..0.6).contains(&ratio), "new / saved edge width {ratio}");

    // across columns nothing moves
    let wide = step_x(0.2, 0.7);
    let out = run(wide.clone(), &instance("reduce_interlace_flicker", false, &[("softness", 4.0)]), 1.0);
    for (a, b) in wide.px.iter().zip(&out.px) {
        assert!((a - b).abs() < 1e-5);
    }
}

/// A new Reduce Interlace Flicker moves the picture up, more the higher the Softness, and not at
/// all at Softness 0; a saved instance does not move it.
#[test]
fn reduce_interlace_flicker_moves_the_picture_up_on_new_instances() {
    let centre =
        |saved: bool, softness: f64| edge_place(&run(step_y(0.2, 0.7), &instance("reduce_interlace_flicker", saved, &[("softness", softness)]), 1.0)).0;
    let still = centre(true, 4.0);
    let (s1, s5) = (centre(false, 1.0), centre(false, 5.0));
    assert!(s1 < still - 0.5, "Softness 1 moves up: {s1} vs {still}");
    assert!(s5 < s1 - 1.0, "Softness 5 moves further up: {s5} vs {s1}");
    assert!((centre(false, 4.0) - still).abs() > 1.0, "a new instance differs from a saved one in place");
    let flat = step_y(0.2, 0.7);
    let zero = run(flat.clone(), &instance("reduce_interlace_flicker", false, &[("softness", 0.0)]), 1.0);
    assert_eq!(zero.px, flat.px, "Softness 0 leaves the picture alone");
    // the shift scales with the preview, like the blur
    let half = edge_place(&run(step_y(0.2, 0.7), &instance("reduce_interlace_flicker", false, &[("softness", 5.0)]), 0.5)).0;
    assert!(half > s5, "half resolution moves less: {half} vs {s5}");
}

#[test]
fn reduce_interlace_flicker_keeps_the_same_source_shift_at_every_preview_scale() {
    let img = step_y(0.2, 0.7);
    let centre = edge_place(&img).0;
    let e = instance("reduce_interlace_flicker", false, &[("softness", 1.0)]);
    let source_shift = |scale| (centre - edge_place(&run(img.clone(), &e, scale)).0) / scale;
    let full = source_shift(1.0);
    for scale in [0.5, 0.25, 0.125, 0.0625] {
        let shift = source_shift(scale);
        assert!((shift - full).abs() < 0.01, "scale {scale}: {shift} source rows vs {full} at full resolution");
    }
}

/// A saved instance keeps the filter it was made with.
#[test]
fn saved_instances_keep_their_old_filters() {
    let ctx = cx(1.0);
    for id in ["sharpen", "unsharp_mask"] {
        let saved = FxOp::eval(&instance(id, true, &[("amount", 40.0)]), &ctx, 32, 8).expect("op");
        let new = FxOp::eval(&instance(id, false, &[("amount", 40.0)]), &ctx, 32, 8).expect("op");
        assert!(matches!(saved, FxOp::Unsharp { .. }), "{id}: {saved:?}");
        assert!(!matches!(new, FxOp::Unsharp { .. }), "{id}: {new:?}");
    }
    // Reduce Interlace Flicker: three boxes of sigma = Softness, exactly as before
    let mut expected = step_y(0.2, 0.7);
    gaussian(&mut expected, 0.0, 3.0, true);
    let got = run(step_y(0.2, 0.7), &instance("reduce_interlace_flicker", true, &[("softness", 3.0)]), 1.0);
    assert_eq!(got.px, expected.px);
}

/// The new filters work on tiny working images and at preview scales without panicking or
/// vanishing: Sharpen keeps showing at 1/2 and 1/4, and hostile values stay finite.
#[test]
fn new_filters_survive_preview_scales_and_hostile_values() {
    for px_scale in [0.25, 0.5, 2.0] {
        let out = run(step_x(0.4, 0.6), &instance("sharpen", false, &[("amount", 100.0)]), px_scale);
        assert!(level(&out, 16, 4) > 0.6 + 0.005, "px_scale {px_scale}");
        let out = run(step_x(0.4, 0.6), &instance("unsharp_mask", false, &[("amount", 200.0), ("radius", 2.0)]), px_scale);
        assert!(level(&out, 16, 4) > 0.6, "px_scale {px_scale}");
    }
    for (id, p) in [
        ("sharpen", vec![("amount", 4000.0)]),
        ("unsharp_mask", vec![("amount", 1e30), ("radius", 1e30), ("threshold", 255.0)]),
        ("reduce_interlace_flicker", vec![("softness", 1e30)]),
    ] {
        let out = run(Image::filled(1, 1, [0.5, 0.2, 0.1, 1.0]), &instance(id, false, &p), 1.0);
        assert!(out.px.iter().all(|v| v.is_finite()), "{id}");
        let out = run(step_x(0.1, 0.9), &instance(id, false, &p), 1.0);
        assert!(out.px.iter().all(|v| v.is_finite()), "{id}");
    }
}

/// In a Rec.2100 PQ or HLG sequence a specular edge above 1.0 gets a halo on both sides: the bright
/// side rises and the dark side falls. (The SDR upper clamp used to drop the rise and keep the fall.)
#[test]
fn hdr_specular_edges_get_a_halo_on_both_sides() {
    use filmcraft_color::WorkingSpace::{Rec2100Hlg, Rec2100Pq};
    let (w, h) = (32usize, 8usize);
    let mut img = Image::filled(w, h, [0.5, 0.5, 0.5, 1.0]);
    for y in 0..h {
        for x in w / 2..w {
            img.px[(y * w + x) * 4..(y * w + x) * 4 + 3].copy_from_slice(&[4.0, 4.0, 4.0]);
        }
    }
    for working in [Rec2100Pq, Rec2100Hlg] {
        for (id, params) in [("sharpen", vec![("amount", 20.0)]), ("unsharp_mask", vec![("amount", 100.0), ("radius", 2.0)])] {
            let mut out = img.clone();
            apply(&mut out, &instance(id, false, &params), &cx_in(1.0, working));
            let (dark, bright) = (out.get(15, 4)[0], out.get(16, 4)[0]);
            assert!(bright > 4.0 + 0.01, "{id} {working:?}: the specular side gets brighter ({bright})");
            assert!(dark < 0.5 - 0.005, "{id} {working:?}: the dark side gets darker ({dark})");
            // far from the edge nothing changes
            assert!((out.get(2, 4)[0] - 0.5).abs() < 1e-4 && (out.get(29, 4)[0] - 4.0).abs() < 1e-3, "{id} {working:?}");
        }
    }
}
