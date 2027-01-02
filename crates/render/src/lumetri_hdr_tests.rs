//! Color Grading in HDR working spaces (known cd/m² values through PQ and HLG) and HSL Secondary ▸
//! Refine (Denoise, Blur of the key).

use filmcraft_color::{GradeSpace, REFERENCE_WHITE_NITS, WorkingSpace};
use filmcraft_project::{EffectInstance, ParamValue, find_effect};
use filmcraft_time::Tick;

use crate::Image;
use crate::effects::{FxCtx, apply};

const RW: f32 = REFERENCE_WHITE_NITS as f32;

fn cx(working: WorkingSpace) -> FxCtx<'static> {
    FxCtx { t: Tick::ZERO, px_scale: 1.0, mask_scale: 1.0, seconds: 0.0, timecode: "", clip_name: "", project: None, env: None, frame_rate: 24.0, working }
}

fn lumetri(params: &[(&str, ParamValue)]) -> EffectInstance {
    let mut e = find_effect("lumetri").unwrap().instance();
    for (k, v) in params {
        e.params.get_mut(*k).unwrap_or_else(|| panic!("no param {k}")).value = v.clone();
    }
    e
}

/// A row of grey pixels at these cd/m², graded; returns their cd/m² afterwards.
fn grade(working: WorkingSpace, nits: &[f32], e: &EffectInstance) -> Vec<f32> {
    let mut img = Image::new(nits.len(), 1);
    for (i, n) in nits.iter().enumerate() {
        img.px[i * 4..i * 4 + 4].copy_from_slice(&[n / RW, n / RW, n / RW, 1.0]);
    }
    apply(&mut img, e, &cx(working));
    (0..nits.len()).map(|i| img.px[i * 4 + 1] * RW).collect()
}

fn close(got: &[f32], want: &[f32], rel: f32) {
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() <= w.abs() * rel + 0.02, "got {got:?}, want {want:?}");
    }
}

const F: fn(f64) -> ParamValue = ParamValue::Float;
const LEVELS: [f32; 6] = [1.0, 26.0, 100.0, 203.0, 1000.0, 4000.0];

#[test]
fn identity_keeps_hdr_highlights_in_pq_and_hlg() {
    let e = lumetri(&[]);
    close(&grade(WorkingSpace::Rec2100Pq, &LEVELS, &e), &LEVELS, 2e-3);
    // HLG signal tops out around 12× its peak's scene light: 4000 cd/m² is still inside
    close(&grade(WorkingSpace::Rec2100Hlg, &LEVELS, &e), &LEVELS, 2e-3);
    // the same grade in a Rec. 709 sequence clips at SDR white (1.0 = 203 cd/m² here)
    let sdr = grade(WorkingSpace::Rec709, &[1000.0], &e);
    assert!((sdr[0] - RW).abs() < 0.5, "{sdr:?}");
}

#[test]
fn exposure_is_stops_of_light_in_hdr() {
    let e = lumetri(&[("exposure", F(1.0))]);
    let want: Vec<f32> = LEVELS.iter().map(|n| n * 2.0).collect();
    close(&grade(WorkingSpace::Rec2100Pq, &LEVELS, &e), &want, 3e-3);
    close(&grade(WorkingSpace::Rec2100Hlg, &LEVELS[..5], &e), &want[..5], 3e-3);
    let e = lumetri(&[("exposure", F(-2.0))]);
    close(&grade(WorkingSpace::Rec2100Pq, &[400.0, 4000.0], &e), &[100.0, 1000.0], 3e-3);
}

#[test]
fn whites_and_contrast_scale_with_hdr_white() {
    // Whites +100 stretches the signal so 85 % of HDR White becomes HDR White
    for white in [1000.0f32, 4000.0] {
        let gs = GradeSpace::new(WorkingSpace::Rec2100Pq, white);
        let e = lumetri(&[("whites", F(100.0)), ("hdr_white", F(white as f64))]);
        let src = gs.nits_of_signal(0.85);
        let got = grade(WorkingSpace::Rec2100Pq, &[0.0, src], &e);
        assert!(got[0].abs() < 1e-3, "black stays black");
        assert!((got[1] - white).abs() < white * 3e-3, "HDR White {white}: {src} cd/m² → {} (want {white})", got[1]);
    }
    // Contrast pivots on the middle of the HDR White range and leaves speculars above it alone
    let gs = GradeSpace::new(WorkingSpace::Rec2100Pq, 1000.0);
    let (mid, dark, bright) = (gs.nits_of_signal(0.5), gs.nits_of_signal(0.3), gs.nits_of_signal(0.7));
    let e = lumetri(&[("contrast", F(60.0))]);
    let got = grade(WorkingSpace::Rec2100Pq, &[mid, dark, bright, 4000.0], &e);
    assert!((got[0] - mid).abs() < mid * 3e-3, "pivot {mid} → {}", got[0]);
    assert!(got[1] < dark && got[2] > bright, "{got:?}");
    assert!((got[3] - 4000.0).abs() < 4000.0 * 3e-3, "specular kept: {}", got[3]);
    // the same in HLG: reference white is 75 % of a 1000 cd/m² display's signal
    let hlg = GradeSpace::new(WorkingSpace::Rec2100Hlg, 1000.0);
    assert!((hlg.signal_of_nits(203.0) - 0.75).abs() < 2e-3);
    let e = lumetri(&[("whites", F(100.0))]);
    let got = grade(WorkingSpace::Rec2100Hlg, &[hlg.nits_of_signal(0.85)], &e);
    assert!((got[0] - 1000.0).abs() < 4.0, "{got:?}");
}

/// Negative Contrast moves HDR White down; speculars above it move with it (keeping their distance
/// from white in the graded signal), so a gradient across HDR White never falls and has no step,
/// in PQ and HLG (at -100 everything up to white is flat).
#[test]
fn negative_contrast_is_continuous_across_hdr_white() {
    for working in [WorkingSpace::Rec2100Pq, WorkingSpace::Rec2100Hlg] {
        let gs = GradeSpace::new(working, 1000.0);
        // signal 0.8 … 1.2 of HDR White, in fine steps
        let nits: Vec<f32> = (0..81).map(|i| gs.nits_of_signal(0.8 + 0.4 * i as f32 / 80.0)).collect();
        for c in [-100.0, -50.0] {
            let got = grade(working, &nits, &lumetri(&[("contrast", F(c))]));
            let sig: Vec<f32> = got.iter().map(|n| gs.signal_of_nits(*n)).collect();
            let steps: Vec<f32> = sig.windows(2).map(|w| w[1] - w[0]).collect();
            let mean = steps.iter().sum::<f32>() / steps.len() as f32;
            for (i, d) in steps.iter().enumerate() {
                assert!(*d >= -1e-5 && *d <= 3.0 * mean, "{working:?} contrast {c}: step {i} is {d} (mean {mean})");
            }
            // a specular keeps its distance from the graded HDR White
            let k = 1.0 + c as f32 / 100.0;
            let white = 0.5 + 0.5 * k;
            let spec = gs.signal_of_nits(grade(working, &[gs.nits_of_signal(1.15)], &lumetri(&[("contrast", F(c))]))[0]);
            assert!((spec - (white + 0.15)).abs() < 3e-3, "{working:?} contrast {c}: specular at {spec}, want {}", white + 0.15);
        }
    }
}

/// HDR Specular still scales speculars after negative Contrast has moved them down with HDR White:
/// it works on their distance from the graded white.
#[test]
fn hdr_specular_follows_negative_contrast() {
    for working in [WorkingSpace::Rec2100Pq, WorkingSpace::Rec2100Hlg] {
        let gs = GradeSpace::new(working, 1000.0);
        let src = gs.nits_of_signal(1.15);
        for c in [-100.0, -50.0] {
            let white = 0.5 + 0.5 * (1.0 + c as f32 / 100.0);
            let spec = |s: f64| gs.signal_of_nits(grade(working, &[src], &lumetri(&[("contrast", F(c)), ("hdr_specular", F(s))]))[0]);
            for (s, want) in [(0.0, white + 0.15), (-100.0, white), (100.0, white + 0.3)] {
                let got = spec(s);
                assert!((got - want).abs() < 3e-3, "{working:?} contrast {c}, specular {s}: {got}, want {want}");
            }
        }
    }
}

#[test]
fn hdr_specular_sets_highlights_above_hdr_white() {
    let e = lumetri(&[("hdr_specular", F(-100.0))]);
    let got = grade(WorkingSpace::Rec2100Pq, &[203.0, 1000.0, 4000.0], &e);
    close(&got, &[203.0, 1000.0, 1000.0], 3e-3);
    let gs = GradeSpace::new(WorkingSpace::Rec2100Pq, 1000.0);
    let e = lumetri(&[("hdr_specular", F(50.0))]);
    let got = grade(WorkingSpace::Rec2100Pq, &[1000.0, 4000.0], &e);
    let want = gs.nits_of_signal(1.0 + (gs.signal_of_nits(4000.0) - 1.0) * 1.5);
    close(&got, &[1000.0, want], 3e-3);
    // no effect in SDR (the slider is HDR-only)
    let sdr = grade(WorkingSpace::Rec709, &[150.0], &lumetri(&[("hdr_specular", F(-100.0))]));
    assert!((sdr[0] - 150.0).abs() < 0.2);
}

#[test]
fn curves_span_the_hdr_range() {
    // a luma curve lifting the middle: 0.5 → 0.6 of the HDR Range
    let curve = ParamValue::Curve(vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]);
    for range in [1000.0f32, 2000.0] {
        let gs = GradeSpace::new(WorkingSpace::Rec2100Pq, range);
        let e = lumetri(&[("curve_luma", curve.clone()), ("curves_hdr_range", F(range as f64))]);
        let got = grade(WorkingSpace::Rec2100Pq, &[gs.nits_of_signal(0.5), range, 6000.0], &e);
        close(&got, &[gs.nits_of_signal(0.6), range, 6000.0], 4e-3);
    }
}

/// A 40×40 image: grey background, a red 16×16 square, and isolated red speckles.
fn keyed_image() -> Image {
    let mut img = Image::filled(40, 40, [0.2, 0.2, 0.2, 1.0]);
    let red = [0.8, 0.02, 0.02, 1.0];
    for y in 12..28 {
        for x in 12..28 {
            img.px[(y * 40 + x) * 4..][..4].copy_from_slice(&red);
        }
    }
    for (x, y) in [(3, 3), (35, 6), (5, 33), (33, 34), (20, 4)] {
        img.px[(y * 40 + x) * 4..][..4].copy_from_slice(&red);
    }
    img
}

fn key(denoise: f64, blur: f64) -> Image {
    let mut img = keyed_image();
    let e = lumetri(&[
        ("hsl_on", ParamValue::Bool(true)),
        ("hsl_hue", F(0.0)),
        ("hsl_hue_range", F(40.0)),
        ("hsl_show_mask", ParamValue::Choice(3)),
        ("hsl_denoise", F(denoise)),
        ("hsl_blur", F(blur)),
    ]);
    apply(&mut img, &e, &cx(WorkingSpace::Rec709));
    img
}

#[test]
fn hsl_refine_denoise_removes_speckles() {
    let m = |img: &Image, x: usize, y: usize| filmcraft_color::linear_to_srgb(img.get(x, y)[1]);
    let raw = key(0.0, 0.0);
    assert!(m(&raw, 3, 3) > 0.9 && m(&raw, 20, 20) > 0.9 && m(&raw, 8, 20) < 0.01, "the key: speckles and square");
    let clean = key(100.0, 0.0);
    for (x, y) in [(3, 3), (35, 6), (5, 33), (33, 34), (20, 4)] {
        assert!(m(&clean, x, y) < 0.05, "speckle at {x},{y}: {}", m(&clean, x, y));
    }
    assert!(m(&clean, 20, 20) > 0.95, "the square stays keyed");
    // half denoise: half way
    let half = key(50.0, 0.0);
    assert!((0.3..0.7).contains(&m(&half, 3, 3)), "{}", m(&half, 3, 3));
}

#[test]
fn hsl_refine_blur_softens_the_key() {
    let soft = |img: &Image| (0..40).filter(|&x| (0.05..0.95).contains(&img.get(x, 20)[1])).count();
    let hard = key(0.0, 0.0);
    assert_eq!(soft(&hard), 0, "a hard key");
    let blurred = key(0.0, 25.0);
    let n = soft(&blurred);
    assert!(n >= 6, "soft edge pixels: {n}");
    // the key's total is kept (blur only moves it around)
    let total = |img: &Image| (0..40 * 40).map(|i| filmcraft_color::linear_to_srgb(img.px[i * 4 + 1])).sum::<f32>();
    assert!((total(&blurred) - total(&hard)).abs() / total(&hard) < 0.05);
    // the correction follows the refined key: a hue shift inside, soft at the edge
    let mut img = keyed_image();
    let e =
        lumetri(&[("hsl_on", ParamValue::Bool(true)), ("hsl_hue", F(0.0)), ("hsl_hue_range", F(40.0)), ("hsl_hue_shift", F(120.0)), ("hsl_denoise", F(100.0))]);
    apply(&mut img, &e, &cx(WorkingSpace::Rec709));
    let inside = img.get(20, 20);
    assert!(inside[1] > inside[0], "red turned green inside: {inside:?}");
    let speck = img.get(3, 3);
    assert!(speck[0] > speck[1], "speckle left alone after denoise: {speck:?}");
}

/// #5204: a key limit at the end of its range includes that end. Saturation Min 0 keys greys,
/// Luma Min 0 keys black and the darkest greys fully, and Luma Max 100 keys white; a limit inside
/// the range still leaves the other side out.
#[test]
fn hsl_key_limits_at_the_range_ends_include_the_ends() {
    // greys (hue 0, saturation 0) at these display levels
    let levels = [0.0f32, 0.02, 0.05, 0.10, 0.5, 0.98, 1.0];
    let key = |sat_min: f64, luma_min: f64, luma_max: f64| {
        let mut img = Image::new(levels.len(), 1);
        for (i, v) in levels.iter().enumerate() {
            let l = filmcraft_color::srgb_to_linear(*v);
            img.px[i * 4..i * 4 + 4].copy_from_slice(&[l, l, l, 1.0]);
        }
        let e = lumetri(&[
            ("hsl_on", ParamValue::Bool(true)),
            ("hsl_hue", F(0.0)),
            ("hsl_sat_min", F(sat_min)),
            ("hsl_luma_min", F(luma_min)),
            ("hsl_luma_max", F(luma_max)),
            ("hsl_show_mask", ParamValue::Choice(3)),
        ]);
        apply(&mut img, &e, &cx(WorkingSpace::Rec709));
        (0..levels.len()).map(|i| filmcraft_color::linear_to_srgb(img.get(i, 0)[1])).collect::<Vec<f32>>()
    };
    // the darks: black and the darkest greys are in, mid grey is out
    let dark = key(0.0, 0.0, 20.0);
    assert!(dark[..4].iter().all(|m| *m > 0.99), "black and dark greys keyed: {dark:?}");
    assert!(dark[4] < 0.01, "mid grey out: {dark:?}");
    // the lights: white and near white are in
    let light = key(0.0, 80.0, 100.0);
    assert!(light[5] > 0.99 && light[6] > 0.99 && light[4] < 0.01, "white keyed, mid grey out: {light:?}");
    // limits inside the range still exclude: a Saturation Min above 0 leaves greys out, a Luma
    // Min above 0 leaves black out
    assert!(key(10.0, 0.0, 20.0).iter().all(|m| *m < 0.01), "greys out above Saturation Min 0");
    assert!(key(0.0, 5.0, 20.0)[0] < 0.01, "black out above Luma Min 0");
}

/// A single correction should undo the same perceptual hue drift on two different tones.
#[test]
fn oklch_rotates_each_tone_without_moving_lightness_or_chroma() {
    use crate::color_match::oklab;
    use filmcraft_color::spaces::{Gamut, apply3, gamut_matrix, to_f32};
    let to_hdr = to_f32(&gamut_matrix(Gamut::Bt709, Gamut::Bt2020));
    let to_sdr = to_f32(&gamut_matrix(Gamut::Bt2020, Gamut::Bt709));
    let curves = lumetri(&[("hue_vs_hue", ParamValue::Curve(vec![[0.0, 0.5 + 15.0 / 360.0]]))]);
    let secondary = lumetri(&[
        ("hsl_on", ParamValue::Bool(true)),
        ("hsl_hue", F(300.0)),
        ("hsl_hue_range", F(160.0)),
        ("hsl_hue_shift", F(15.0)),
        ("hsl_luma_max", F(100.0)),
        ("hsl_sat_min", F(0.0)),
    ]);
    for (mut effect, param) in [(curves, "curve_hue_space"), (secondary, "hsl_hue_space")] {
        let run = |e: &EffectInstance, working, rgb: [f32; 3]| {
            let mut image = Image::new(1, 1);
            image.px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 1.0]);
            apply(&mut image, e, &cx(working));
            let [r, g, b, _] = image.get(0, 0);
            [r, g, b]
        };
        let sample = [0.4, 0.16, 0.5];
        let legacy = run(&effect, WorkingSpace::Rec709, sample);
        effect.params.remove(param);
        assert_eq!(legacy, run(&effect, WorkingSpace::Rec709, sample));
        effect.params.insert(param.into(), filmcraft_project::Param::new(ParamValue::Choice(1)));
        for working in WorkingSpace::ALL {
            for color in [[0.4, 0.16, 0.5], [0.55, 0.16, 0.38]] {
                let hdr = working != WorkingSpace::Rec709;
                let input = if hdr { apply3(&to_hdr, color.map(|v| v * 12.0)) } else { color };
                let out = run(&effect, working, input);
                let before = oklab(if hdr { apply3(&to_sdr, input) } else { input });
                let after = oklab(if hdr { apply3(&to_sdr, out) } else { out });
                let (s, c) = 15_f32.to_radians().sin_cos();
                let [l, a, b] = before;
                let expected = [l, a * c - b * s, a * s + b * c];
                assert!(
                    expected.iter().zip(after).all(|(want, got)| (want - got).abs() < 0.001),
                    "{param} {working:?}: {before:?} -> {after:?}, expected {expected:?}"
                );
            }
        }
        if param == "hsl_hue_space" {
            let green = [0.13, 0.42, 0.09];
            let out = run(&effect, WorkingSpace::Rec709, green);
            assert!(green.iter().zip(out).all(|(a, b)| (a - b).abs() < 1e-5), "outside the key");
        }
    }
}
