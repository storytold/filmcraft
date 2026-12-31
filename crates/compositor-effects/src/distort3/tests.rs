use super::*;
use crate::{EffectEnv, MaskShape, Params};

fn img(w: u32, h: u32) -> Image {
    crate::util::gen_image(w, h, |x, y| [x as f32 / w as f32, y as f32 / h as f32, ((x * 7 + y * 3) % 11) as f32 / 11.0, 1.0])
}

/// Run with Point defaults scaled to the layer (like `instantiate`).
fn run(id: &str, set: &[(&str, Value)], im: Image, masks: &[MaskShape]) -> Buf {
    let s = crate::find(id).unwrap();
    let ls = [im.width as f64, im.height as f64];
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    for ps in &s.params {
        if let (ParamUi::Point, Value::Vec2(v)) = (&ps.ui, &ps.default) {
            params.values.insert(ps.id.to_string(), Value::Vec2([v[0] * ls[0], v[1] * ls[1]]));
        }
    }
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{id}: {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let env = EffectEnv { masks, ..Default::default() };
    let ctx = EffectCtx { params: &params, time: 0.5, layer_size: ls, seed: 1, adjustment: false, env };
    crate::apply(s, &ctx, Buf { img: im, offset: [0.0, 0.0], scale: 1.0 })
}

fn maxd(a: &Image, b: &Image) -> f32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.data.iter().zip(&b.data).map(|(p, q)| (0..4).map(|i| (p[i] - q[i]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max)
}

fn rect_mask(x0: f64, y0: f64, x1: f64, y1: f64) -> MaskShape {
    MaskShape { name: "m".into(), points: vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]], closed: true, inverted: false }
}

#[test]
fn identity_at_neutral_settings() {
    let im = img(40, 30);
    let cases: &[(&str, Vec<(&str, Value)>)] = &[
        ("ec.distort.ccbender", vec![]),
        ("ec.distort.ccpowerpin", vec![]),
        ("ec.distort.ccripplepulse", vec![]),
        ("ec.distort.ccslant", vec![]),
        ("ec.distort.ccsmear", vec![("reach", num(0.0))]),
        ("ec.distort.ccsplit", vec![("split", num(0.0))]),
        ("ec.distort.ccsplit2", vec![("split1", num(0.0)), ("split2", num(0.0))]),
        ("ec.distort.smear", vec![]),
        ("ec.distort.reshape", vec![]),
        ("ec.distort.twirllegacy", vec![]),
        ("ec.distort.warp", vec![("warpStyle", Value::Enum(5))]),
        ("ec.distort.upscale", vec![]),
    ];
    for (id, set) in cases {
        let o = run(id, set, im.clone(), &[]);
        assert!(maxd(&o.img, &im) < 1e-5, "{id} not identity");
        assert_eq!(o.offset, [0.0, 0.0], "{id}");
    }
    // Power pin with perspective 0 at default corners is also identity.
    let o = run("ec.distort.ccpowerpin", &[("perspective", num(0.0))], im.clone(), &[]);
    assert!(maxd(&o.img, &im) < 1e-4);
}

#[test]
fn all_deterministic() {
    let im = img(36, 28);
    let masks = [rect_mask(8.0, 8.0, 16.0, 16.0), rect_mask(12.0, 10.0, 22.0, 20.0), rect_mask(2.0, 2.0, 34.0, 26.0)];
    let cases: &[(&str, Vec<(&str, Value)>)] = &[
        ("ec.distort.ccbender", vec![("amount", num(40.0)), ("style", Value::Enum(3))]),
        ("ec.distort.ccblobbylize", vec![]),
        ("ec.distort.ccpowerpin", vec![("topLeft", pt(5.0, 3.0)), ("perspective", num(40.0))]),
        ("ec.distort.ccripplepulse", vec![("pulseLevel", num(80.0))]),
        ("ec.distort.ccslant", vec![("slant", num(30.0)), ("stretching", Value::Bool(true))]),
        ("ec.distort.ccsmear", vec![]),
        ("ec.distort.ccsplit", vec![]),
        ("ec.distort.ccsplit2", vec![("split2", num(10.0))]),
        ("ec.distort.smear", vec![("sourceMask", Value::Enum(1)), ("boundaryMask", Value::Enum(3)), ("maskOffset", pt(4.0, 2.0))]),
        ("ec.distort.reshape", vec![("sourceMask", Value::Enum(1)), ("destinationMask", Value::Enum(2)), ("boundaryMask", Value::Enum(3))]),
        ("ec.distort.twirllegacy", vec![("angle", num(90.0))]),
        ("ec.distort.warp", vec![("bend", num(50.0)), ("horizontalDistortion", num(20.0))]),
        ("ec.distort.upscale", vec![("scale", num(200.0))]),
    ];
    for (id, set) in cases {
        let a = run(id, set, im.clone(), &masks);
        let b = run(id, set, im.clone(), &masks);
        assert_eq!(a.img, b.img, "{id}");
        assert!(a.img.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{id}");
        assert!(a.img.width != im.width || a.img.height != im.height || maxd(&a.img, &im) > 1e-3, "{id} did nothing");
    }
}

#[test]
fn blobbylize_cut_away_thresholds_a_height_ramp() {
    // AE oracle: Cut Away is a linear height threshold with a ~1 px antialiased edge.
    let im = crate::util::gen_image(1920, 8, |x, _| {
        let h = x as f32 / 1920.0;
        [h, h, h, 1.0]
    });
    let o = run("ec.distort.ccblobbylize", &[("property", Value::Enum(0)), ("softness", num(0.0)), ("cutAway", num(25.0))], im, &[]);
    assert_eq!(o.img.get(400, 4)[3], 0.0, "below Cut Away must be transparent");
    assert_eq!(o.img.get(560, 4)[3], 1.0, "above Cut Away must be opaque");
    let edge = o.img.get(480, 4)[3];
    assert!((0.45..=0.55).contains(&edge), "edge alpha {edge} is not a one-pixel threshold");
    let partial = (450..510).filter(|&x| (0.001..0.999).contains(&o.img.get(x, 4)[3])).count();
    assert!(partial <= 2, "{partial} antialiased columns instead of one");
}

#[test]
fn blobbylize_cut_away_100_is_empty() {
    // Regression: the old clamp to 0.99 left the top of the ramp opaque at Cut Away 100.
    let im = crate::util::gen_image(1920, 8, |x, _| {
        let h = x as f32 / 1920.0;
        [h, h, h, 1.0]
    });
    let o = run("ec.distort.ccblobbylize", &[("property", Value::Enum(0)), ("softness", num(0.0)), ("cutAway", num(100.0))], im, &[]);
    assert!(o.img.data.iter().all(|p| p[3] == 0.0), "Cut Away 100 left opaque pixels");
}

#[test]
fn blobbylize_cut_away_100_clears_an_opaque_edge() {
    // An opaque source reaches h = 1 on the high side of an edge; the gradient antialias
    // used to leave m = 0.5 there, so Cut Away 100 still produced visible pixels.
    let im = crate::util::gen_image(64, 8, |x, _| if x < 32 { [1.0; 4] } else { [0.0; 4] });
    let o = run("ec.distort.ccblobbylize", &[("property", Value::Enum(3)), ("softness", num(0.0)), ("cutAway", num(100.0))], im, &[]);
    assert!(o.img.data.iter().all(|p| p[3] == 0.0), "Cut Away 100 left an opaque edge");
}

#[test]
fn blobbylize_softness_warps_a_step_matte_inward() {
    // AE oracle T2: a self alpha step at x = 960, Softness 20, Cut Away 0 puts the matte
    // edge at about x = 946, not at the source edge. The PR's matte-preserving version
    // left it at 960; the effect must warp the source matte.
    let im = crate::util::gen_image(1920, 32, |x, _| if x < 960 { [1.0; 4] } else { [0.0; 4] });
    let o = run(
        "ec.distort.ccblobbylize",
        &[
            ("property", Value::Enum(3)),
            ("softness", num(20.0)),
            ("cutAway", num(0.0)),
            ("ambient", num(100.0)),
            ("diffuse", num(0.0)),
            ("specular", num(0.0)),
            ("metal", num(0.0)),
        ],
        im,
        &[],
    );
    assert!(o.img.get(945, 16)[3] > 0.95, "the matte did not move inward: {}", o.img.get(945, 16)[3]);
    assert!(o.img.get(949, 16)[3] < 0.05, "source alpha leaked past the warped edge");
    assert_eq!(o.img.get(960, 16)[3], 0.0, "the source matte was preserved instead of warped");
}

/// A text layer's buffer: 20 × 10 opaque pixels at (90, 45)–(110, 55) of its comp-sized
/// (200 × 100) layer bounds, after `id` with `set`.
fn on_text(id: &str, set: &[(&str, Value)]) -> Buf {
    let s = crate::find(id).unwrap();
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    for (k, v) in set {
        assert!(params.values.contains_key(*k), "{id}: {k}");
        params.values.insert(k.to_string(), v.clone());
    }
    let mut im = Image::new(20, 10);
    im.data.iter_mut().for_each(|p| *p = [1.0; 4]);
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [200.0, 100.0], seed: 1, adjustment: false, env: Default::default() };
    crate::apply(s, &ctx, Buf { img: im, offset: [-90.0, -45.0], scale: 1.0 })
}

/// Alpha at layer point `p` (0 outside the buffer).
fn alpha_at(b: &Buf, p: [f64; 2]) -> f32 {
    let (x, y) = b.to_px(p);
    b.img.get(x.floor() as i64, y.floor() as i64)[3]
}

/// #659: CC Smear and CC Tiler on a text layer reach past the text's box to the layer bounds
/// (comp-sized, as in After Effects), not cut off where the glyphs end.
#[test]
fn effects_on_text_reach_past_its_box() {
    let smear = on_text("ec.distort.ccsmear", &[("from", pt(100.0, 50.0)), ("to", pt(140.0, 50.0)), ("reach", num(100.0)), ("radius", num(30.0))]);
    assert!(alpha_at(&smear, [130.0, 50.0]) > 0.9, "the smear is cut off at the text's box");
    assert!(smear.img.width < 200, "it grows only as far as pixels move");
    let tiles = on_text("ec.distort.cctiler", &[("scale", num(50.0)), ("center", pt(100.0, 50.0))]);
    assert!(alpha_at(&tiles, [100.0, 50.0]) > 0.9);
    assert!(alpha_at(&tiles, [2.0, 50.0]) > 0.9, "tiles fill the layer bounds");
    assert!(alpha_at(&tiles, [50.0, 50.0]) < 0.1);
    // A footage layer's buffer is its bounds already: no change.
    let o = run("ec.distort.ccsmear", &[], img(40, 30), &[]);
    assert_eq!((o.img.width, o.img.height, o.offset), (40, 30, [0.0, 0.0]));
}

#[test]
fn every_warp_style_runs_and_bends() {
    let im = img(40, 30);
    for s in 0..WARP_STYLES.len() as u32 {
        for axis in 0..2 {
            let o = run("ec.distort.warp", &[("warpStyle", Value::Enum(s)), ("warpAxis", Value::Enum(axis)), ("bend", num(50.0))], im.clone(), &[]);
            let pad = o.offset[0] as u32;
            // The layer centre's neighbourhood is still made of source pixels.
            assert!(o.img.get(pad as i64 + 20, pad as i64 + 15)[3] > 0.5, "style {s}");
            assert!(o.img.width > im.width);
        }
    }
    // Arch with positive bend raises the middle of the layer: the top edge in the middle
    // moves up (opaque pixels above the original top).
    let o = run("ec.distort.warp", &[("warpStyle", Value::Enum(3)), ("bend", num(50.0))], im.clone(), &[]);
    let pad = o.offset[1] as i64;
    assert!(o.img.get(o.offset[0] as i64 + 20, pad - 3)[3] > 0.5);
    assert!(o.img.get(o.offset[0] as i64 + 1, pad - 3)[3] < 0.5);
}

#[test]
fn power_pin_moves_corners() {
    let im = img(20, 20);
    // Pin to the right half: output x in 10..20 shows the whole layer squeezed.
    let set = [("topLeft", pt(10.0, 0.0)), ("bottomLeft", pt(10.0, 20.0))];
    let o = run("ec.distort.ccpowerpin", &set, im.clone(), &[]);
    assert_eq!(o.img.get(3, 10)[3], 0.0);
    let px = o.img.get(15, 10);
    assert!((px[0] - 0.5).abs() < 0.1, "{px:?}");
}

fn negative_pin_side(side: &str, uv: [f64; 2]) {
    let im = crate::util::gen_image(64, 40, |_, _| [0.8, 0.2, 0.1, 1.0]);
    for pins in [[[0.0, 0.0], [64.0, 0.0], [64.0, 40.0], [0.0, 40.0]], [[16.0, 12.0], [48.0, 8.0], [50.0, 32.0], [12.0, 36.0]]] {
        let mut set: Vec<_> = ["topLeft", "topRight", "bottomRight", "bottomLeft"].into_iter().zip(pins).map(|(id, p)| (id, pt(p[0], p[1]))).collect();
        set.push((side, num(-25.0)));
        let m = Mat3::square_to_quad(pins.map(|p| vec2(p[0], p[1])));
        let at = m.apply(vec2(uv[0], uv[1]));
        for perspective in [0.0, 40.0, 100.0] {
            let mut set = set.clone();
            set.push(("perspective", num(perspective)));
            let o = run("ec.distort.ccpowerpin", &set, im.clone(), &[]);
            let px = o.img.get((at.x + o.offset[0]).floor() as i64, (at.y + o.offset[1]).floor() as i64);
            assert!(px[3] > 0.9 && px[0] > 0.7, "{side} perspective {perspective} at {at:?}, offset {:?}: {px:?}", o.offset);
        }
    }
}

#[test]
fn power_pin_negative_top_extends_past_the_pins() {
    negative_pin_side("expandTop", [0.5, -0.15]);
}

#[test]
fn power_pin_negative_left_extends_past_the_pins() {
    negative_pin_side("expandLeft", [-0.15, 0.5]);
}

#[test]
fn power_pin_negative_right_extends_past_the_pins() {
    negative_pin_side("expandRight", [1.15, 0.5]);
}

#[test]
fn power_pin_negative_bottom_extends_past_the_pins() {
    negative_pin_side("expandBottom", [0.5, 1.15]);
}

#[test]
fn power_pin_positive_expansion_keeps_its_crop() {
    let im = crate::util::gen_image(64, 40, |_, _| [0.8, 0.2, 0.1, 1.0]);
    let o = run("ec.distort.ccpowerpin", &[("expandLeft", num(25.0))], im, &[]);
    assert_eq!((o.img.width, o.img.height), (64, 40));
    assert_eq!(o.img.get(2, 20)[3], 0.0);
    assert!(o.img.get(32, 20)[3] > 0.99);
}

// A small, already-padded adjustment buffer puts both sides of the projective horizon
// within reach without allocating the maximum padding used for an unbounded expansion.
fn pin_across_pole(perspective: f64) -> Buf {
    let spec = crate::find("ec.distort.ccpowerpin").unwrap();
    let size = [64.0, 40.0];
    let mut params = Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), crate::default_value(ps, size))).collect() };
    for (id, value) in [
        ("topLeft", pt(0.0, 2.5)),
        ("topRight", pt(64.0, 2.5)),
        ("bottomRight", pt(48.0, 6.5)),
        ("bottomLeft", pt(16.0, 6.5)),
        ("expandTop", num(-60.0)),
        ("perspective", num(perspective)),
    ] {
        params.values.insert(id.to_string(), value);
    }
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment: true, env: Default::default() };
    let mut b = Buf { img: Image::filled(64, 40, [0.8, 0.2, 0.1, 1.0]), offset: [0.0; 2], scale: 1.0 };
    b.pad(16);
    cc_power_pin(&ctx, b)
}

fn pin_pixel(b: &Buf, x: i64, y: i64) -> [f32; 4] {
    b.img.get(x + b.offset[0] as i64, y + b.offset[1] as i64)
}

#[test]
fn power_pin_padding_is_bounded_at_a_perspective_pole() {
    let q = [[0.0, 0.0], [64.0, 0.0], [48.0, 40.0], [16.0, 40.0]];
    let uv = power_pin_domain([0.0, 24.0, 64.0, 40.0], [64.0, 40.0]);
    let requested = power_pin_pad(q, uv, 1.0, [64, 40]);
    assert!(requested > 0 && requested <= 4097);
    let allowed = crate::pad_within_budget(64, 40, requested);
    assert!((64_u64 + 2 * u64::from(allowed)) * (40 + 2 * u64::from(allowed)) <= 16_777_216);
    assert_eq!(power_pin_pad([[0.0; 2]; 4], uv, 1.0, [64, 40]), 0);
    let out = pin_across_pole(100.0);
    assert!(pin_pixel(&out, 32, 4)[3] > 0.99, "the front-facing quad still draws");
    assert_eq!(pin_pixel(&out, 32, 35), [0.0; 4], "the far side of the horizon must not repeat the layer's top rows");
}

#[test]
fn power_pin_partial_perspective_does_not_request_the_pole_padding_limit() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    let uv = power_pin_domain([0.0, 24.0, 64.0, 40.0], [64.0, 40.0]);
    assert!(power_pin_pad(q, uv, 0.4, [64, 40]) < 64, "the blended inverse has a finite visible extent");
}

#[test]
fn power_pin_partial_bounds_retain_the_other_paths() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    let uv = [0.0, -1.5, 1.0, 1.0];
    for perspective in [0.0, 1.0] {
        assert!(power_pin_partial_padding(q, uv, perspective, [64, 40]).is_none());
    }
    assert!(power_pin_partial_padding(q, [0.0, 0.0, 1.0, 1.0], 0.4, [64, 40]).is_none());
    let irregular = [q[0], q[1], q[2], [17.0, 7.5]];
    assert!(power_pin_partial_padding(irregular, uv, 0.4, [64, 40]).is_none());
    assert_eq!(power_pin_pad(irregular, uv, 0.4, [64, 40]), 4097);
}

#[test]
fn power_pin_partial_perspective_rejects_the_back_projective_branch() {
    let out = pin_across_pole(90.0);
    assert!(pin_pixel(&out, 32, 4)[3] > 0.99);
    assert_eq!(pin_pixel(&out, 32, 35), [0.0; 4], "blending the inverse must not resurrect the back-facing branch");
}

#[test]
fn power_pin_partial_perspective_rejects_a_back_facing_source() {
    let out = pin_across_pole(40.0);
    assert!(pin_pixel(&out, 32, -1)[3] > 0.99, "front-facing expansion remains visible");
    assert_eq!(pin_pixel(&out, 32, -5), [0.0; 4], "the blended source coordinate must remain in the front projective domain");
}

#[test]
fn power_pin_zero_perspective_keeps_bilinear_expansion_across_the_projective_pole() {
    let out = pin_across_pole(0.0);
    assert!(pin_pixel(&out, 32, -3)[3] > 0.99, "the bilinear mapping has no projective pole");
}

#[test]
fn power_pin_zero_denominator_is_transparent() {
    let out = pin_across_pole(100.0);
    assert_eq!(pin_pixel(&out, 32, 10), [0.0; 4], "the inverse horizon lies exactly on this pixel centre");
}

#[test]
fn power_pin_unstretch_expands_pinned_region() {
    let im = crate::util::gen_image(24, 16, |_, _| [1.0, 0.0, 0.0, 1.0]);
    let inset = [("topLeft", pt(6.0, 4.0)), ("topRight", pt(18.0, 4.0)), ("bottomRight", pt(18.0, 12.0)), ("bottomLeft", pt(6.0, 12.0))];
    let opaque = |o: &Buf| o.img.data.iter().filter(|p| p[3] > 0.99).count();
    let off = run("ec.distort.ccpowerpin", &inset, im.clone(), &[]);
    assert_eq!(opaque(&off), 96);
    let mut set = inset.to_vec();
    set.push(("unstretch", Value::Bool(true)));
    let on = run("ec.distort.ccpowerpin", &set, im.clone(), &[]);
    assert_eq!(opaque(&on), 24 * 16);
    assert!(on.img.get(0, 0)[3] > 0.99);
    // Default corners are the identity either way.
    let id = run("ec.distort.ccpowerpin", &[("unstretch", Value::Bool(true))], im.clone(), &[]);
    assert!(maxd(&id.img, &im) < 1e-4);
}

/// #3492: an Expansion side moves that edge of the source rectangle by a percent of the layer
/// size. When two opposite sides add up to less than -100 % the edges cross and the rectangle
/// flips: Top -200 and Bottom -100 take rows 40 down to 0 of a 20-row layer, a mirrored copy
/// squeezed into the bottom half (the top half samples below the layer and is transparent).
/// -100 for both (the most the old minimum allowed) mirrors the whole layer.
#[test]
fn power_pin_crossed_expansion_flips_the_source() {
    let im = img(20, 20);
    let o = run("ec.distort.ccpowerpin", &[("expandTop", num(-200.0)), ("expandBottom", num(-100.0))], im.clone(), &[]);
    assert_eq!((o.img.width, o.img.height), (20, 20));
    // Output row 15: v = 15.5 / 20, source y = 40 - 40 v = 9 (between rows 8 and 9).
    let px = o.img.get(10, 15);
    assert!((px[1] - 8.5 / 20.0).abs() < 1e-3, "{px:?}");
    assert_eq!(o.img.get(10, 5)[3], 0.0);
    let both = run("ec.distort.ccpowerpin", &[("expandTop", num(-100.0)), ("expandBottom", num(-100.0))], im.clone(), &[]);
    // Source y = 20 - 20 v = 4.5, row 4's centre.
    let px = both.img.get(10, 15);
    assert!((px[1] - 4.0 / 20.0).abs() < 1e-3, "{px:?}");
}

/// #3492: Expansions at the ends of -200..1000 render
/// finite images: all sides at either end, flipped sources, a zero-size source (Top -50, Bottom
/// -50), and Unstretch, which divides by the source size (a zero size renders transparent).
#[test]
fn power_pin_is_finite_at_the_expansion_extremes() {
    let im = img(24, 16);
    let pins = [("topLeft", pt(3.0, -4.0)), ("topRight", pt(26.0, 2.0)), ("bottomRight", pt(20.0, 18.0)), ("bottomLeft", pt(-2.0, 14.0))];
    let sides = ["expandTop", "expandLeft", "expandRight", "expandBottom"];
    let cases = [
        ([-200.0; 4], false),
        ([1000.0; 4], false),
        ([-50.0, 0.0, 0.0, -50.0], false),
        ([0.0, -200.0, -200.0, 0.0], false),
        ([-200.0, 1000.0, -200.0, 1000.0], true),
        ([-100.0, -150.0, 50.0, -200.0], false),
    ];
    for unstretch in [false, true] {
        for perspective in [100.0, 40.0] {
            let mut base: Vec<(&str, Value)> = pins.to_vec();
            base.push(("unstretch", Value::Bool(unstretch)));
            base.push(("perspective", num(perspective)));
            let size = |o: &Buf| (o.img.width, o.img.height);
            let neutral = size(&run("ec.distort.ccpowerpin", &base, im.clone(), &[]));
            for (ex, extends) in &cases {
                let mut set = base.clone();
                set.extend(sides.iter().zip(ex).map(|(s, v)| (*s, num(*v))));
                let o = run("ec.distort.ccpowerpin", &set, im.clone(), &[]);
                let at = format!("{ex:?} unstretch {unstretch} perspective {perspective}");
                if unstretch || !extends {
                    assert_eq!(size(&o), neutral, "{at}");
                } else {
                    assert!(o.img.width > neutral.0 && o.img.height > neutral.1, "negative expansion grows past the pinned quad: {at}");
                }
                assert!(u64::from(o.img.width) * u64::from(o.img.height) <= 16_777_216, "{at}");
                for p in &o.img.data {
                    assert!(p.iter().all(|c| c.is_finite()) && (0.0..=1.0).contains(&p[3]), "{at}: {p:?}");
                }
            }
        }
    }
}

#[test]
fn split_opens_a_gap() {
    let im = img(40, 30);
    let o = run("ec.distort.ccsplit", &[("split", num(40.0))], im.clone(), &[]);
    assert_eq!(o.img.get(20, 15)[3], 0.0);
    assert_eq!(o.img.get(2, 2), im.get(2, 2));
}

#[test]
fn slant_shears_from_floor() {
    let im = img(20, 20);
    let o = run("ec.distort.ccslant", &[("slant", num(50.0))], im.clone(), &[]);
    let pad = o.offset[0] as i64;
    // Bottom row stays put; the top row shifts right by ~10 px.
    assert!((o.img.get(pad + 5, pad + 19)[0] - im.get(5, 19)[0]).abs() < 0.05);
    assert!((o.img.get(pad + 15, pad)[0] - im.get(5, 0)[0]).abs() < 0.08);
}

#[test]
fn reshape_moves_source_to_destination() {
    // A bright square at the source mask; reshape to a shifted destination mask.
    let im = crate::util::gen_image(40, 40, |x, y| if (10..20).contains(&x) && (10..20).contains(&y) { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] });
    let masks = [rect_mask(10.0, 10.0, 20.0, 20.0), rect_mask(16.0, 10.0, 26.0, 20.0), rect_mask(0.0, 0.0, 40.0, 40.0)];
    let o = run("ec.distort.reshape", &[("sourceMask", Value::Enum(1)), ("destinationMask", Value::Enum(2)), ("boundaryMask", Value::Enum(3))], im, &masks);
    assert!(o.img.get(24, 15)[0] > 0.8, "{:?}", o.img.get(24, 15));
    assert!(o.img.get(11, 15)[0] < 0.3, "{:?}", o.img.get(11, 15));
}

#[test]
fn reshape_correspondence_points_steer_the_match() {
    // Matching outlines with a zero pair change nothing; a quarter-turn offset twists.
    let im = img(40, 40);
    let masks = [rect_mask(10.0, 10.0, 30.0, 30.0), rect_mask(10.0, 10.0, 30.0, 30.0), rect_mask(0.0, 0.0, 40.0, 40.0)];
    let base = [("sourceMask", Value::Enum(1)), ("destinationMask", Value::Enum(2)), ("boundaryMask", Value::Enum(3))];
    let same = run("ec.distort.reshape", &[base.as_slice(), &[("correspondencePoints", Value::Str("0,0".into()))]].concat(), im.clone(), &masks);
    assert!(maxd(&same.img, &im) < 1e-3, "matching outlines: no change");
    let twisted = run("ec.distort.reshape", &[base.as_slice(), &[("correspondencePoints", Value::Str("0.25,0".into()))]].concat(), im.clone(), &masks);
    assert!(maxd(&twisted.img, &im) > 0.1);
    // Fraction mapping.
    assert!((map_fraction(&[(0.0, 0.0), (0.5, 0.25)], 0.125, true) - 0.25).abs() < 1e-9);
    assert!((map_fraction(&[(0.2, 0.0)], 0.9, true) - 0.1).abs() < 1e-9);
}

#[test]
fn upscale_grows_about_centre() {
    let im = img(20, 10);
    let o = run("ec.distort.upscale", &[("scale", num(200.0)), ("detail", num(0.0))], im.clone(), &[]);
    assert_eq!((o.img.width, o.img.height), (40, 20));
    // Grown about the layer centre: layer point (0,0) now sits at buffer pixel (10,5), so the
    // centre (10,5) lands in the middle of the 40×20 buffer.
    assert_eq!(o.offset, [10.0, 5.0]);
    let c = o.img.sample_bilinear(20.0, 10.0);
    assert!((c[0] - im.sample_bilinear(10.0, 5.0)[0]).abs() < 0.03);
}

#[test]
fn twirl_legacy_rotates_inside_radius() {
    let im = img(40, 40);
    let o = run("ec.distort.twirllegacy", &[("angle", num(180.0)), ("radius", num(100.0))], im.clone(), &[]);
    assert!(maxd(&o.img, &im) > 0.1);
    // Corners lie outside the radius.
    assert_eq!(o.img.get(0, 0), im.get(0, 0));
}

#[test]
fn half_resolution_matches_scaled_geometry() {
    // Bender at scale 0.5: the buffer is half size, parameters in layer pixels.
    let s = crate::find("ec.distort.ccbender").unwrap();
    let mut params = Params { values: s.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
    params.values.insert("amount".into(), num(30.0));
    params.values.insert("top".into(), pt(20.0, 0.0));
    params.values.insert("base".into(), pt(20.0, 40.0));
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [40.0, 40.0], seed: 1, adjustment: false, env: Default::default() };
    let full = crate::apply(s, &ctx, Buf { img: img(40, 40), offset: [0.0; 2], scale: 1.0 });
    let half = crate::apply(s, &ctx, Buf { img: effectcraft_raster::resample(&img(40, 40), 20, 20), offset: [0.0; 2], scale: 0.5 });
    let a = full.img.sample_bilinear(20.0, 4.0)[3];
    let b = half.img.sample_bilinear(10.0, 2.0)[3];
    assert!((a - b).abs() < 0.3);
}

fn partial_pin(q: [[f64; 2]; 4], scale: f64, adjustment: bool, padding: u32, expansions: &[(&str, f64)], perspective: f64) -> Buf {
    let size = [64.0, 40.0];
    let spec = crate::find("ec.distort.ccpowerpin").unwrap();
    let mut params = Params { values: spec.params.iter().map(|ps| (ps.id.to_string(), crate::default_value(ps, size))).collect() };
    for (id, point) in ["topLeft", "topRight", "bottomRight", "bottomLeft"].into_iter().zip(q) {
        params.values.insert(id.to_string(), Value::Vec2(point));
    }
    for &(side, value) in expansions {
        params.values.insert(side.to_string(), num(value));
    }
    params.values.insert("perspective".to_string(), num(perspective));
    let ctx = EffectCtx { params: &params, time: 0.0, layer_size: size, seed: 1, adjustment, env: Default::default() };
    let mut b = Buf { img: Image::filled((size[0] * scale) as u32, (size[1] * scale) as u32, [0.8, 0.2, 0.1, 1.0]), offset: [0.0; 2], scale };
    b.pad(padding);
    cc_power_pin(&ctx, b)
}

#[test]
fn power_pin_partial_pole_keeps_visible_pixels_in_a_compact_ordinary_buffer() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    let uv = power_pin_domain([0.0, 24.0, 64.0, 40.0], [64.0, 40.0]);
    // Fail before rendering on the old path: this ordinary layer must not request the cap.
    assert!(power_pin_pad(q, uv, 0.4, [64, 40]) < 64);
    for (pins, side) in [
        (q, "expandTop"),
        (q.map(|[x, y]| [x, y + x / 8.0]), "expandTop"),
        (q.map(|[x, y]| [64.0 - x, y]), "expandTop"),
        (q.map(|[x, y]| [x + 20.0, y + 15.0]), "expandTop"),
        (q.map(|[x, y]| [y, 64.0 - x]), "expandTop"),
        ([q[0], q[3], q[2], q[1]], "expandLeft"),
        ([[16.0, 2.5], [48.0, 2.5], [64.0, 6.5], [0.0, 6.5]], "expandBottom"),
    ] {
        for scale in [1.0, 0.5] {
            let out = partial_pin(pins, scale, false, 0, &[(side, -60.0)], 40.0);
            assert!(u64::from(out.img.width) * u64::from(out.img.height) < 20_000);
            // Adjustment buffers bypass extent calculation: compare every reference pixel,
            // including transparency beyond the new bounds, rather than only sharing a bound.
            let reference = partial_pin(pins, scale, true, 64, &[(side, -60.0)], 40.0);
            for y in 0..reference.img.height {
                for x in 0..reference.img.width {
                    let point = (i64::from(x) - reference.offset[0] as i64, i64::from(y) - reference.offset[1] as i64);
                    let actual = pin_pixel(&out, point.0, point.1);
                    let expected = reference.img.get(i64::from(x), i64::from(y));
                    for channel in 0..4 {
                        assert!(
                            (actual[channel] - expected[channel]).abs() < 1e-5,
                            "pins {pins:?}, scale {scale}, point {point:?}: {actual:?} vs {expected:?}"
                        );
                    }
                }
            }
        }
    }
    let out = partial_pin(q, 1.0, false, 0, &[("expandTop", -60.0)], 40.0);
    assert_eq!(out.img.height - out.offset[1] as u32, 40, "the existing bottom already covers the visible result");
    assert_eq!(pin_pixel(&out, 32, -5), [0.0; 4]);
    assert!(pin_pixel(&out, 32, -1)[3] > 0.99, "front-facing expansion remains visible");
    assert!(pin_pixel(&out, 32, 4)[3] > 0.99, "front-facing quad remains visible");
    assert_eq!(pin_pixel(&out, 32, 35), [0.0; 4], "the back projective sheet remains transparent");
}

#[test]
fn power_pin_partial_bounds_stay_compact_on_approach_to_the_pole() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    for expansion in [-49.9, -50.0, -50.1] {
        let uv = power_pin_domain([0.0, -expansion / 100.0 * 40.0, 64.0, 40.0], [64.0, 40.0]);
        assert!(power_pin_pad(q, uv, 0.4, [64, 40]) < 64, "expansion {expansion}");
        let out = partial_pin(q, 1.0, false, 0, &[("expandTop", expansion)], 40.0);
        assert!(u64::from(out.img.width) * u64::from(out.img.height) < 20_000);
        assert!(pin_pixel(&out, 32, -1)[3] > 0.99, "front expansion at {expansion}");
    }
}

#[test]
fn power_pin_unextended_domains_keep_the_legacy_partial_mapping() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    let cases: &[&[(&str, f64)]] = &[&[("expandTop", 0.0)], &[("expandTop", 10.0)], &[("expandTop", -100.0), ("expandBottom", -100.0)]];
    for &expansions in cases {
        let out = partial_pin(q, 1.0, false, 0, expansions, 60.0);
        assert!(pin_pixel(&out, 32, 18)[3] > 0.99, "the legacy blended source lies inside the layer: {expansions:?}");
    }
}

#[test]
fn power_pin_source_sheet_boundary_uses_a_shared_precision_band() {
    let q = [[0.0, 2.5], [64.0, 2.5], [48.0, 6.5], [16.0, 6.5]];
    for (delta, opaque) in [(-1e-9, false), (1e-9, false), (-1e-7, false), (1e-7, false), (-1e-4, false), (1e-4, true)] {
        let fraction = 2.0 / 3.0 + delta;
        let out = partial_pin(q, 1.0, true, 16, &[("expandTop", -60.0)], fraction * 100.0);
        let alpha = pin_pixel(&out, 32, -6)[3];
        if opaque {
            assert!(alpha > 0.99, "unambiguous front side: delta {delta}, alpha {alpha}");
        } else {
            assert_eq!(alpha, 0.0, "back-facing and f32-ambiguous samples remain transparent: delta {delta}");
        }
    }
}
