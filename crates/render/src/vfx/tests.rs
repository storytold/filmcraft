//! Tests for the M5.11 video effects: every effect runs, stays finite and in range, and is
//! deterministic; neutral parameters are the identity; each effect has a known-value check; the
//! frame/track environment works through the real compositor.

use std::sync::Arc;

use filmcraft_project::{EffectKind, Interpolation, Keyframe, Param, ParamKind, find_effect};

use super::*;

fn cx() -> FxCtx<'static> {
    FxCtx {
        t: Tick::ZERO,
        px_scale: 1.0,
        mask_scale: 1.0,
        seconds: 0.0,
        timecode: "01:00:00:00",
        clip_name: "clip",
        project: None,
        env: None,
        frame_rate: 24.0,
        working: filmcraft_color::WorkingSpace::Rec709,
    }
}

fn inst(id: &str) -> EffectInstance {
    find_effect(id).unwrap_or_else(|| panic!("no effect {id}")).instance()
}

fn set(e: &mut EffectInstance, k: &str, v: ParamValue) {
    e.params.get_mut(k).unwrap_or_else(|| panic!("{}: no param {k}", e.effect)).value = v;
}
fn setf(e: &mut EffectInstance, k: &str, v: f64) {
    set(e, k, ParamValue::Float(v));
}

/// A deterministic textured test picture (straight sRGB-ish values in linear premultiplied form).
fn picture(w: usize, h: usize) -> Image {
    let mut img = Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let n = noise3(x as f32 / 6.0, y as f32 / 6.0, 0.5, 9) * 0.25;
            let c = [(0.2 + 0.6 * u + n).clamp(0.0, 1.0), (0.3 + 0.5 * v - n).clamp(0.0, 1.0), (0.5 + 0.4 * (u - v) + n * 0.5).clamp(0.0, 1.0)];
            let l = dec(c);
            img.px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[l[0], l[1], l[2], 1.0]);
        }
    }
    img
}

fn run(id: &str, e: &EffectInstance, img: &Image, cx: &FxCtx) -> Image {
    let mut o = img.clone();
    crate::effects::apply(&mut o, e, cx);
    let _ = id;
    o
}

fn max_diff(a: &Image, b: &Image) -> f32 {
    a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

/// The ids this milestone added or rebuilt.
const NEW_IDS: &[&str] = &[
    "lighting_effects",
    "bokeh_blur",
    "channel_blur",
    "compound_blur",
    "focus_blur",
    "reduce_interlace_flicker",
    "asc_cdl",
    "video_limiter",
    "vignette",
    "corner_pin",
    "magnify",
    "spherize",
    "turbulent_displace",
    "warp_stabilizer",
    "gradient",
    "channel_mix",
    "color_replace",
    "rounded_crop",
    "vr_blur",
    "vr_chromatic_aberrations",
    "vr_color_gradients",
    "vr_denoise",
    "vr_digital_glitch",
    "vr_fractal_noise",
    "vr_glow",
    "vr_plane_to_sphere",
    "vr_projection",
    "vr_rotate_sphere",
    "vr_sharpen",
    "alpha_adjust",
    "logo_cutout",
    "echo_glow",
    "edge_glow",
    "glint",
    "light_leaks",
    "rgb_split",
    "volumetric_rays",
    "wonder_glow",
    "long_shadow",
    "brush_strokes",
    "color_emboss",
    "roughen_edges",
    "posterize_time",
    "rotate_3d",
    "auto_reframe",
    "camera_shake",
    "grow",
    "shrink",
    "move",
    "spin",
    "spacer",
    "wiggle",
    "auto_align",
    "cineon_converter",
    "clone",
    "stroke",
    "metadata_burnin",
    "echo",
    "lightning",
    "cell_pattern",
    "checkerboard",
    "ellipse",
    "paint_bucket",
    "write_on",
    "alpha_glow",
    "block_dissolve",
    "directional_blur_legacy",
    "gaussian_blur_legacy",
    "gradient_wipe_legacy",
    "linear_wipe_legacy",
    "magnify_legacy",
    "mosaic_legacy",
    "noise_legacy",
    "twirl_legacy",
    // rebuilt
    "ultra_key",
    "lens_flare",
    "track_matte",
    "simple_text",
    "noise",
    "mosaic",
];

#[test]
fn every_new_effect_is_defined_as_video() {
    for id in NEW_IDS {
        let d = find_effect(id).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(d.kind, EffectKind::Video, "{id}");
        assert!(!d.category.is_empty(), "{id}");
        for p in &d.params {
            if let ParamKind::Float { min, max, .. } = p.kind {
                let v = p.default.as_f64().unwrap();
                assert!(v >= min && v <= max, "{id}.{} default {v} outside {min}..{max}", p.id);
            }
        }
    }
}

/// Push every float parameter towards its soft maximum so the code paths run.
fn pushed(id: &str) -> EffectInstance {
    let def = find_effect(id).unwrap();
    let mut e = def.instance();
    for (pid, p) in e.params.iter_mut() {
        if let ParamValue::Float(v) = &mut p.value
            && let Some(ParamKind::Float { soft_max, soft_min, .. }) = def.param(pid).map(|d| &d.kind)
        {
            *v = (*v + (soft_max - soft_min) * 0.3).min(*soft_max);
        }
    }
    e
}

#[test]
fn every_effect_is_finite_in_range_and_deterministic() {
    let img = picture(40, 28);
    let c = FxCtx { seconds: 0.4, ..cx() };
    for id in NEW_IDS {
        for e in [inst(id), pushed(id)] {
            let a = run(id, &e, &img, &c);
            let b = run(id, &e, &img, &c);
            assert_eq!(a.px, b.px, "{id} not deterministic");
            assert_eq!((a.w, a.h), (img.w, img.h), "{id} changed size");
            for p in a.px.as_chunks::<4>().0 {
                assert!(p.iter().all(|v| v.is_finite()), "{id}: {p:?}");
                assert!(p[3] >= -1e-4 && p[3] <= 1.0 + 1e-3, "{id}: alpha {}", p[3]);
                assert!(p[..3].iter().all(|v| *v >= -1e-3), "{id}: negative {p:?}");
            }
        }
    }
}

#[test]
fn every_choice_value_runs() {
    let img = picture(24, 16);
    for id in NEW_IDS {
        let def = find_effect(id).unwrap();
        for p in &def.params {
            if let ParamKind::Choice(opts) = p.kind {
                for i in 0..opts.len() {
                    let mut e = pushed(id);
                    set(&mut e, p.id, ParamValue::Choice(i as u32));
                    let o = run(id, &e, &img, &cx());
                    assert!(o.px.iter().all(|v| v.is_finite()), "{id}.{}={i}", p.id);
                }
            }
        }
    }
}

#[test]
fn neutral_parameters_are_identity() {
    let img = picture(32, 24);
    let cases: Vec<(&str, Vec<(&str, ParamValue)>)> = vec![
        ("asc_cdl", vec![]),
        ("channel_mix", vec![]),
        ("vignette", vec![("amount", ParamValue::Float(0.0))]),
        ("corner_pin", vec![]),
        ("spherize", vec![]),
        ("turbulent_displace", vec![("amount", ParamValue::Float(0.0))]),
        ("rotate_3d", vec![]),
        ("grow", vec![]),
        ("spin", vec![]),
        ("alpha_adjust", vec![]),
        ("rounded_crop", vec![("radius", ParamValue::Float(0.0))]),
        ("block_dissolve", vec![]),
        ("gradient_wipe_legacy", vec![]),
        ("linear_wipe_legacy", vec![]),
        ("channel_blur", vec![]),
        ("bokeh_blur", vec![("amount", ParamValue::Float(0.0))]),
        ("reduce_interlace_flicker", vec![]),
        ("vr_blur", vec![]),
        ("vr_sharpen", vec![]),
        ("vr_denoise", vec![]),
        ("vr_digital_glitch", vec![]),
        ("vr_chromatic_aberrations", vec![]),
        ("vr_rotate_sphere", vec![]),
        ("vr_projection", vec![]),
        ("rgb_split", vec![("amount", ParamValue::Float(0.0))]),
        ("color_replace", vec![("target", ParamValue::Color([0.0, 0.0, 0.0, 1.0])), ("similarity", ParamValue::Float(0.0))]),
        ("clone", vec![("columns", ParamValue::Float(1.0))]),
        ("auto_align", vec![("horizontal", ParamValue::Choice(0)), ("vertical", ParamValue::Choice(0))]),
        ("auto_align", vec![]),
        ("magnify", vec![("magnification", ParamValue::Float(100.0))]),
        ("stroke", vec![("width", ParamValue::Float(0.0))]),
        ("long_shadow", vec![("length", ParamValue::Float(0.0))]),
        ("roughen_edges", vec![("border", ParamValue::Float(0.0))]),
        ("posterize_time", vec![]),
        ("echo", vec![]),
        ("warp_stabilizer", vec![]),
        ("track_matte", vec![]),
        ("noise", vec![]),
        ("noise_legacy", vec![]),
        ("gaussian_blur_legacy", vec![]),
        ("directional_blur_legacy", vec![]),
        ("video_limiter", vec![("compression", ParamValue::Choice(0))]),
        ("cineon_converter", vec![("conversion", ParamValue::Choice(2)), ("black10", ParamValue::Float(95.0)), ("white10", ParamValue::Float(685.0))]),
        ("light_leaks", vec![("intensity", ParamValue::Float(0.0))]),
        ("lens_flare", vec![("brightness", ParamValue::Float(0.0))]),
        ("simple_text", vec![("text", ParamValue::Text(String::new()))]),
    ];
    for (id, params) in cases {
        let mut e = inst(id);
        for (k, v) in params {
            set(&mut e, k, v);
        }
        let o = run(id, &e, &img, &cx());
        let d = max_diff(&o, &img);
        // in-range values pass the limiter's knee untouched; Cineon log→log at the default points
        assert!(d < 2e-3, "{id} not identity: max diff {d}");
    }
}

fn enc_px(img: &Image, x: usize, y: usize) -> [f32; 4] {
    let p = img.get(x, y);
    let c = enc(Image::unpremul(p));
    [c[0], c[1], c[2], p[3]]
}
fn solid(w: usize, h: usize, c: [f32; 3]) -> Image {
    let l = dec(c);
    Image::filled(w, h, [l[0], l[1], l[2], 1.0])
}
fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

#[test]
fn asc_cdl_known_values() {
    // slope 2, offset 0.1, power 2 on 0.2 → (0.5)² = 0.25; saturation 0 → luma
    let out = color::cdl([0.2, 0.2, 0.2], [2.0; 3], [0.1; 3], [2.0; 3], 1.0);
    assert!(out.iter().all(|v| close(*v, 0.25, 1e-6)), "{out:?}");
    let grey = color::cdl([1.0, 0.0, 0.0], [1.0; 3], [0.0; 3], [1.0; 3], 0.0);
    assert!(grey.iter().all(|v| close(*v, 0.2126, 1e-5)), "{grey:?}");
    let mut e = inst("asc_cdl");
    setf(&mut e, "r_slope", 2.0);
    let o = run("asc_cdl", &e, &solid(4, 4, [0.25, 0.25, 0.25]), &cx());
    let p = enc_px(&o, 1, 1);
    assert!(close(p[0], 0.5, 2e-3) && close(p[1], 0.25, 2e-3), "{p:?}");
}

#[test]
fn channel_mix_swaps_channels() {
    let mut e = inst("channel_mix");
    for (k, v) in [("rr", 0.0), ("rb", 100.0), ("bb", 0.0), ("br", 100.0)] {
        setf(&mut e, k, v);
    }
    let o = run("channel_mix", &e, &solid(4, 4, [0.8, 0.4, 0.1]), &cx());
    let p = enc_px(&o, 0, 0);
    assert!(close(p[0], 0.1, 2e-3) && close(p[1], 0.4, 2e-3) && close(p[2], 0.8, 2e-3), "{p:?}");
}

#[test]
fn video_limiter_clips_super_whites() {
    let img = Image::filled(4, 4, [3.0, 3.0, 3.0, 1.0]);
    let o = run("video_limiter", &inst("video_limiter"), &img, &cx());
    let p = o.get(0, 0);
    assert!(p[0] <= 1.0 + 1e-4 && p[0] > 0.9, "{p:?}");
    // 105 IRE allows a little more
    let mut e = inst("video_limiter");
    set(&mut e, "clip_level", ParamValue::Choice(5));
    set(&mut e, "compression", ParamValue::Choice(0));
    let o = run("video_limiter", &e, &img, &cx());
    assert!(o.get(0, 0)[0] > 1.0, "{:?}", o.get(0, 0));
    // gamut warning paints the clipped pixels
    let mut e = inst("video_limiter");
    set(&mut e, "gamut_warning", ParamValue::Bool(true));
    let o = run("video_limiter", &e, &img, &cx());
    let p = o.get(0, 0);
    assert!(p[0] > 0.9 && p[1] < 0.01, "{p:?}");
    // the limiter keeps legal R′G′B′ and the luma knee
    let v = color::limit([1.2, 0.2, -0.1], 1.0, 0.0, 2);
    assert!(v.iter().all(|c| *c >= 0.0 && *c <= 1.0), "{v:?}");
}

#[test]
fn vignette_darkens_corners_only() {
    let img = solid(64, 36, [0.6, 0.6, 0.6]);
    let o = run("vignette", &inst("vignette"), &img, &cx());
    assert!(enc_px(&o, 0, 0)[0] < 0.45, "corner {:?}", enc_px(&o, 0, 0));
    assert!(close(enc_px(&o, 32, 18)[0], 0.6, 2e-3), "centre {:?}", enc_px(&o, 32, 18));
}

#[test]
fn corner_pin_maps_corners() {
    let img = picture(40, 30);
    let mut e = inst("corner_pin");
    // shrink the right half to the middle: UR (40,0)→(20,0), LR (40,30)→(20,30)
    set(&mut e, "upper_left", ParamValue::Vec2(Vec2::new(0.0, 0.0)));
    set(&mut e, "lower_left", ParamValue::Vec2(Vec2::new(0.0, 30.0)));
    set(&mut e, "upper_right", ParamValue::Vec2(Vec2::new(20.0, 0.0)));
    set(&mut e, "lower_right", ParamValue::Vec2(Vec2::new(20.0, 30.0)));
    let o = run("corner_pin", &e, &img, &cx());
    assert_eq!(o.get(30, 15)[3], 0.0, "outside the pinned quad is clear");
    // output x maps to source 2x
    let a = o.get(5, 10);
    let b = img.sample_bilinear(11.0, 10.5);
    for k in 0..4 {
        assert!(close(a[k], b[k], 1e-3), "{a:?} {b:?}");
    }
    // the homography helpers invert exactly
    let q = [Vec2::new(3.0, 1.0), Vec2::new(30.0, 5.0), Vec2::new(28.0, 25.0), Vec2::new(1.0, 20.0)];
    let h = distort::square_to_quad(q);
    for (i, (u, v)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].iter().enumerate() {
        let (x, y) = distort::h_apply(&h, *u, *v).unwrap();
        assert!((x - q[i].x).abs() < 1e-9 && (y - q[i].y).abs() < 1e-9);
    }
}

#[test]
fn magnify_and_spherize_enlarge_the_centre() {
    let img = picture(60, 60);
    let o = run("magnify", &inst("magnify"), &img, &cx());
    // 200 %: the pixel 10 px right of centre shows the source 5 px right of centre
    let a = o.get(40, 30);
    let b = img.sample_bilinear(35.25, 30.5);
    for k in 0..3 {
        assert!(close(a[k], b[k], 0.02), "{a:?} {b:?}");
    }
    let mut e = inst("spherize");
    setf(&mut e, "radius", 25.0);
    let o = run("spherize", &e, &img, &cx());
    assert!(max_diff(&o, &img) > 0.01);
    // outside the radius nothing moves
    assert_eq!(o.get(1, 1), img.get(1, 1));
}

#[test]
fn turbulent_displace_moves_pixels_and_pins_edges() {
    let img = picture(48, 48);
    let o = run("turbulent_displace", &inst("turbulent_displace"), &img, &cx());
    assert!(max_diff(&o, &img) > 0.01);
    // Pin All: the corners stay
    for (x, y) in [(0, 0), (47, 0), (0, 47), (47, 47)] {
        let (a, b) = (o.get(x, y), img.get(x, y));
        assert!((0..4).all(|k| close(a[k], b[k], 0.03)), "{x},{y}: {a:?} {b:?}");
    }
    // evolution changes the pattern; seed too
    let mut e = inst("turbulent_displace");
    setf(&mut e, "evolution", 90.0);
    assert!(max_diff(&run("t", &e, &img, &cx()), &o) > 1e-3);
}

#[test]
fn rotate_3d_z_matches_a_2d_rotation() {
    let img = picture(41, 41);
    let mut e = inst("rotate_3d");
    setf(&mut e, "rot_z", 90.0);
    let o = run("rotate_3d", &e, &img, &cx());
    // rotating 90° clockwise about the centre: output (x,y) samples source (y, 41−x)
    let a = o.get(30, 10);
    let b = img.sample_bilinear(10.5, 41.0 - 30.5);
    for k in 0..3 {
        assert!(close(a[k], b[k], 0.02), "{a:?} {b:?}");
    }
    // a Y rotation past 90° shows the back face; Hide Back Face clears it
    setf(&mut e, "rot_z", 0.0);
    setf(&mut e, "rot_y", 180.0);
    set(&mut e, "hide_back", ParamValue::Bool(true));
    assert!(run("r", &e, &img, &cx()).px.iter().all(|v| *v == 0.0));
}

#[test]
fn track_matte_uses_the_other_tracks_alpha_and_luma() {
    struct Env(Image);
    impl FxEnv for Env {
        fn frame(&self, _: f64, _: &EffectInstance) -> Option<Image> {
            None
        }
        fn source_frame(&self, _: f64, _: f32) -> Option<Image> {
            None
        }
        fn track(&self, i: usize) -> Option<Image> {
            (i == 1).then(|| self.0.clone())
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            1.0
        }
        fn clip_offset(&self) -> f64 {
            0.0
        }
        fn frame_rate(&self) -> f64 {
            24.0
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            (8, 4)
        }
        fn source_size(&self) -> (u32, u32) {
            (8, 4)
        }
        fn clip_key(&self) -> u64 {
            1
        }
    }
    // matte: left half opaque white, right half transparent
    let mut matte = Image::new(8, 4);
    for y in 0..4 {
        for x in 0..4 {
            matte.px[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
    }
    let env = Env(matte);
    let c = FxCtx { env: Some(&env), ..cx() };
    let img = solid(8, 4, [0.5, 0.5, 0.5]);
    let mut e = inst("track_matte");
    set(&mut e, "matte", ParamValue::Choice(2));
    let o = run("track_matte", &e, &img, &c);
    assert!(close(o.get(1, 1)[3], 1.0, 1e-4) && close(o.get(6, 1)[3], 0.0, 1e-4));
    set(&mut e, "reverse", ParamValue::Bool(true));
    let o = run("track_matte", &e, &img, &c);
    assert!(close(o.get(1, 1)[3], 0.0, 1e-4) && close(o.get(6, 1)[3], 1.0, 1e-4));
    set(&mut e, "reverse", ParamValue::Bool(false));
    set(&mut e, "composite", ParamValue::Choice(1));
    let o = run("track_matte", &e, &img, &c);
    assert!(close(o.get(1, 1)[3], 1.0, 1e-3) && close(o.get(6, 1)[3], 0.0, 1e-4));
}

/// 4-Color Gradient has a position for each colour (#3682); the old fixed ones are the defaults.
#[test]
fn four_color_gradient_points_default_to_the_old_positions_and_move() {
    let (w, h) = (40usize, 24usize);
    let base = Image::filled(w, h, [0.0, 0.0, 0.0, 1.0]);
    let (fw, fh) = (w as f64, h as f64);
    let old = run("four_color_gradient", &inst("four_color_gradient"), &base, &cx());
    // a project saved before the points existed has no such params
    let mut legacy = inst("four_color_gradient");
    for id in ["p1", "p2", "p3", "p4"] {
        assert!(legacy.params.remove(id).is_some(), "no {id}");
    }
    assert_eq!(max_diff(&old, &run("four_color_gradient", &legacy, &base, &cx())), 0.0, "a project without the points renders as before");
    // the defaults are the corners of the inner quarter box the gradient always used
    let mut explicit = inst("four_color_gradient");
    for (id, (x, y)) in [("p1", (0.25, 0.25)), ("p2", (0.75, 0.25)), ("p3", (0.25, 0.75)), ("p4", (0.75, 0.75))] {
        set(&mut explicit, id, ParamValue::Vec2(Vec2::new(x * fw, y * fh)));
    }
    assert!(max_diff(&old, &run("four_color_gradient", &explicit, &base, &cx())) < 1e-5, "the default points are the old positions");
    // moving the fourth point pulls its colour across the frame
    let mut moved = inst("four_color_gradient");
    set(&mut moved, "p4", ParamValue::Vec2(Vec2::new(0.25 * fw, 0.75 * fh)));
    let m = run("four_color_gradient", &moved, &base, &cx());
    assert!(max_diff(&old, &m) > 0.05, "moving Point 4 changes the picture");
    let (a, b) = (old.get(w / 4, 3 * h / 4), m.get(w / 4, 3 * h / 4));
    assert!(a[0] - b[0] > 0.3, "the pixel at the moved point loses Color 3's red to Color 4 (blue): {a:?} {b:?}");
}

#[test]
fn keyers_known_values() {
    // Ultra Key: pure green screen → transparent, grey foreground → opaque
    let mut img = solid(8, 2, [0.0, 0.8, 0.2]);
    let grey = dec([0.5, 0.45, 0.42]);
    for x in 4..8 {
        for y in 0..2 {
            img.px[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4].copy_from_slice(&[grey[0], grey[1], grey[2], 1.0]);
        }
    }
    let o = run("ultra_key", &inst("ultra_key"), &img, &cx());
    assert!(o.get(1, 0)[3] < 0.05, "screen {:?}", o.get(1, 0));
    assert!(o.get(6, 0)[3] > 0.95, "fg {:?}", o.get(6, 0));
    let mut e = inst("ultra_key");
    set(&mut e, "output", ParamValue::Choice(1));
    let m = run("ultra_key", &e, &img, &cx());
    assert!(m.get(1, 0)[0] < 0.05 && m.get(6, 0)[0] > 0.9 && m.get(1, 0)[3] == 1.0);
    let mut aggressive = inst("ultra_key");
    set(&mut aggressive, "setting", ParamValue::Choice(2));
    let ag = run("ultra_key", &aggressive, &img, &cx());
    let def = run("ultra_key", &inst("ultra_key"), &img, &cx());
    let delta = (0..img.w * img.h).map(|i| (ag.px[i * 4 + 3] - def.px[i * 4 + 3]).abs()).fold(0.0f32, f32::max);
    assert!(delta > 1e-4, "Aggressive Setting left the Default matte unchanged");
    // Alpha Adjust: invert and opacity
    let mut a = Image::filled(2, 2, [0.1, 0.1, 0.1, 0.25]);
    let mut e = inst("alpha_adjust");
    set(&mut e, "invert", ParamValue::Bool(true));
    setf(&mut e, "opacity", 50.0);
    crate::effects::apply(&mut a, &e, &cx());
    assert!(close(a.get(0, 0)[3], 0.375, 1e-5), "{:?}", a.get(0, 0));
    // Logo Cutout: the white background goes, a black logo stays black and opaque
    let mut img = solid(4, 1, [1.0, 1.0, 1.0]);
    img.px[0..4].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
    let o = run("logo_cutout", &inst("logo_cutout"), &img, &cx());
    assert_eq!(o.get(2, 0)[3], 0.0);
    assert!(close(o.get(0, 0)[3], 1.0, 1e-4) && o.get(0, 0)[0] < 1e-4);
    // 50 % grey over white un-multiplies to black at alpha 0.5
    let mut e = inst("logo_cutout");
    setf(&mut e, "threshold", 0.0);
    setf(&mut e, "softness", 100.0);
    let o = run("logo_cutout", &e, &solid(1, 1, [0.5, 0.5, 0.5]), &cx());
    let p = o.get(0, 0);
    assert!(close(p[3], 0.5, 1e-3) && p[0] < 1e-3, "{p:?}");
}

#[test]
fn colour_replace_and_cineon() {
    let o = run("color_replace", &inst("color_replace"), &solid(2, 2, [1.0, 0.0, 0.0]), &cx());
    let p = enc_px(&o, 0, 0);
    assert!(p[2] > 0.9 && p[0] < 0.1, "{p:?}");
    // Cineon: code 685 → white, 95 → black; log→lin→log round trip
    let (b, w) = (95.0, 685.0);
    assert!(close(
        color::cineon_value(685.0 / 1023.0, &color::CineonParams { mode: 0, black: b, white: w, ib: 0.0, iw: 1.0, gamma: 1.7, roll: 0.0 }),
        1.0,
        1e-4
    ));
    assert!(close(
        color::cineon_value(95.0 / 1023.0, &color::CineonParams { mode: 0, black: b, white: w, ib: 0.0, iw: 1.0, gamma: 1.7, roll: 0.0 }),
        0.0,
        1e-4
    ));
    for v in [0.2f32, 0.4, 0.6] {
        let l = color::cineon_value(v, &color::CineonParams { mode: 0, black: b, white: w, ib: 0.0, iw: 1.0, gamma: 1.7, roll: 0.0 });
        let back = color::cineon_value(l, &color::CineonParams { mode: 1, black: b, white: w, ib: 0.0, iw: 1.0, gamma: 1.7, roll: 0.0 });
        assert!(close(back, v, 2e-3), "{v} → {l} → {back}");
    }
}

#[test]
fn lights_add_light_around_highlights() {
    let mut img = solid(48, 48, [0.05, 0.05, 0.05]);
    for y in 22..26 {
        for x in 22..26 {
            img.px[(y * 48 + x) * 4..(y * 48 + x) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
    }
    let total = |i: &Image| i.px.as_chunks::<4>().0.iter().map(|p| p[0] as f64).sum::<f64>();
    for id in ["echo_glow", "glint", "wonder_glow", "volumetric_rays", "edge_glow"] {
        let o = run(id, &inst(id), &img, &cx());
        let added = total(&o) - total(&img);
        assert!(added > 0.5, "{id}: added only {added}");
        assert!(o.get(2, 2)[0] < 0.2, "{id}: lit the far corner {:?}", o.get(2, 2));
    }
    // Glint with 4 rays at 0°: light along the horizontal, not the diagonal
    let mut e = inst("glint");
    setf(&mut e, "rotation", 0.0);
    let o = run("glint", &e, &img, &cx());
    assert!(o.get(38, 24)[0] > o.get(34, 34)[0], "{:?} {:?}", o.get(38, 24), o.get(34, 34));
    // RGB Split: red sampled from the left
    let mut s = Image::new(9, 1);
    s.px[4 * 4..4 * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let mut e = inst("rgb_split");
    setf(&mut e, "amount", 2.0);
    let o = run("rgb_split", &e, &s, &cx());
    assert!(close(o.get(6, 0)[0], 1.0, 1e-4) && close(o.get(2, 0)[2], 1.0, 1e-4) && close(o.get(4, 0)[1], 1.0, 1e-4));
}

#[test]
fn long_shadow_and_stroke_geometry() {
    // a 4×4 opaque square at (4,4) on a transparent 24×24 layer
    let mut img = Image::new(24, 24);
    for y in 4..8 {
        for x in 4..8 {
            img.px[(y * 24 + x) * 4..(y * 24 + x) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
    }
    let mut e = inst("long_shadow");
    setf(&mut e, "angle", 90.0); // to the right
    setf(&mut e, "length", 10.0);
    set(&mut e, "fade", ParamValue::Bool(false));
    setf(&mut e, "opacity", 100.0);
    let o = run("long_shadow", &e, &img, &cx());
    assert!(o.get(14, 5)[3] > 0.8, "shadow to the right {:?}", o.get(14, 5));
    assert!(o.get(20, 5)[3] < 0.2, "ends after Length {:?}", o.get(20, 5));
    assert!(o.get(5, 14)[3] < 0.05, "not below {:?}", o.get(5, 14));
    // Stroke outside 2 px
    let mut e = inst("stroke");
    setf(&mut e, "width", 2.0);
    set(&mut e, "color", ParamValue::Color([1.0, 0.0, 0.0, 1.0]));
    let o = run("stroke", &e, &img, &cx());
    assert!(o.get(9, 5)[0] > 0.9 && o.get(9, 5)[1] < 0.05, "stroke {:?}", o.get(9, 5));
    assert!(o.get(12, 5)[3] < 0.01, "beyond the stroke {:?}", o.get(12, 5));
    assert_eq!(o.get(5, 5), [1.0, 1.0, 1.0, 1.0], "inside untouched");
    // exact distance transform
    let mut inside = vec![false; 7 * 5];
    inside[2 * 7 + 3] = true;
    let d = stylize::distance_to(&inside, 7, 5);
    assert!(close(d[2 * 7 + 3], 0.0, 1e-6) && close(d[0], (9.0f32 + 4.0).sqrt(), 1e-5));
}

#[test]
fn generators_known_values() {
    let img = solid(40, 20, [0.5, 0.5, 0.5]);
    // Gradient: black at the top centre, white at the bottom centre
    let mut e = inst("gradient");
    set(&mut e, "start", ParamValue::Vec2(Vec2::new(20.0, 0.0)));
    set(&mut e, "end", ParamValue::Vec2(Vec2::new(20.0, 20.0)));
    let o = run("gradient", &e, &img, &cx());
    assert!(enc_px(&o, 20, 0)[0] < 0.05 && enc_px(&o, 20, 19)[0] > 0.95 && close(enc_px(&o, 20, 10)[0], 0.525, 0.03));
    // Checkerboard: alternating cells
    let mut e = inst("checkerboard");
    setf(&mut e, "width", 10.0);
    set(&mut e, "anchor", ParamValue::Vec2(Vec2::new(0.0, 0.0)));
    let o = run("checkerboard", &e, &img, &cx());
    assert!(o.get(5, 5)[3] < 0.01 && o.get(15, 5)[3] > 0.99 && o.get(15, 15)[3] < 0.01);
    // Ellipse ring: on the ring opaque, at the centre clear
    let mut e = inst("ellipse");
    setf(&mut e, "width", 16.0);
    setf(&mut e, "height", 16.0);
    setf(&mut e, "thickness", 2.0);
    let o = run("ellipse", &e, &img, &cx());
    assert!(o.get(28, 10)[3] > 0.8 && o.get(20, 10)[3] < 0.01, "{:?} {:?}", o.get(28, 10), o.get(20, 10));
    // Cell Pattern is opaque grey in 0..1
    let o = run("cell_pattern", &inst("cell_pattern"), &img, &cx());
    assert!(o.px.as_chunks::<4>().0.iter().all(|p| p[3] == 1.0 && p[0] >= 0.0 && p[0] <= 1.0 && p[0] == p[1]));
    // Lightning: deterministic per seed, different across seeds and strikes
    let a = run("lightning", &inst("lightning"), &img, &cx());
    let mut e = inst("lightning");
    setf(&mut e, "seed", 5.0);
    assert!(max_diff(&a, &run("lightning", &e, &img, &cx())) > 0.01);
    let later = FxCtx { seconds: 2.0, ..cx() };
    assert!(max_diff(&a, &run("lightning", &inst("lightning"), &img, &later)) > 0.01);
}

#[test]
fn paint_bucket_fills_the_connected_region() {
    // left half red, right half blue; fill at the left
    let mut img = solid(10, 4, [1.0, 0.0, 0.0]);
    let blue = dec([0.0, 0.0, 1.0]);
    for y in 0..4 {
        for x in 5..10 {
            img.px[(y * 10 + x) * 4..(y * 10 + x) * 4 + 4].copy_from_slice(&[blue[0], blue[1], blue[2], 1.0]);
        }
    }
    let mut e = inst("paint_bucket");
    set(&mut e, "point", ParamValue::Vec2(Vec2::new(1.0, 1.0)));
    set(&mut e, "color", ParamValue::Color([0.0, 1.0, 0.0, 1.0]));
    let o = run("paint_bucket", &e, &img, &cx());
    assert!(enc_px(&o, 1, 1)[1] > 0.95 && enc_px(&o, 1, 1)[0] < 0.05);
    assert!(enc_px(&o, 8, 1)[2] > 0.95 && enc_px(&o, 8, 1)[1] < 0.05);
}

#[test]
fn write_on_follows_the_animated_brush() {
    use filmcraft_project::{Interpolation, Keyframe};
    let img = solid(40, 20, [0.0, 0.0, 0.0]);
    let mut e = inst("write_on");
    let p = e.params.get_mut("brush").unwrap();
    p.keyframes = vec![
        Keyframe {
            time: Tick::ZERO,
            value: ParamValue::Vec2(Vec2::new(5.0, 10.0)),
            interp: Interpolation::Linear,
            out_influence: 1.0 / 3.0,
            in_influence: 1.0 / 3.0,
        },
        Keyframe {
            time: Tick::from_seconds_f64(1.0),
            value: ParamValue::Vec2(Vec2::new(35.0, 10.0)),
            interp: Interpolation::Linear,
            out_influence: 1.0 / 3.0,
            in_influence: 1.0 / 3.0,
        },
    ];
    // half way: painted from x=5 to x=20, not beyond
    let c = FxCtx { t: Tick::from_seconds_f64(0.5), seconds: 0.5, ..cx() };
    let o = run("write_on", &e, &img, &c);
    assert!(enc_px(&o, 12, 10)[0] > 0.9, "{:?}", enc_px(&o, 12, 10));
    assert!(enc_px(&o, 30, 10)[0] < 0.05, "{:?}", enc_px(&o, 30, 10));
}

#[test]
fn transform_presets_animate_over_the_clip() {
    struct Env;
    impl FxEnv for Env {
        fn frame(&self, _: f64, _: &EffectInstance) -> Option<Image> {
            None
        }
        fn source_frame(&self, _: f64, _: f32) -> Option<Image> {
            None
        }
        fn track(&self, _: usize) -> Option<Image> {
            None
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            2.0
        }
        fn clip_offset(&self) -> f64 {
            0.0
        }
        fn frame_rate(&self) -> f64 {
            24.0
        }
        fn media_timecode(&self) -> String {
            "00:00:10:00".into()
        }
        fn sequence_time(&self, display: filmcraft_time::TimeDisplay) -> Option<String> {
            let r = filmcraft_time::FrameRate::FPS_24;
            Some(filmcraft_time::format_time(r.tick_of(40), r, false, display, 48_000))
        }
        fn media_time(&self, display: filmcraft_time::TimeDisplay) -> Option<String> {
            let r = filmcraft_time::FrameRate::FPS_24;
            Some(filmcraft_time::format_time(r.tick_of(240), r, false, display, 48_000))
        }
        fn file_name(&self) -> String {
            "A001.mov".into()
        }
        fn sequence_name(&self) -> String {
            "Seq".into()
        }
        fn sequence_size(&self) -> (u32, u32) {
            (40, 40)
        }
        fn source_size(&self) -> (u32, u32) {
            (40, 40)
        }
        fn clip_key(&self) -> u64 {
            2
        }
    }
    let env = Env;
    let img = picture(40, 40);
    let end = FxCtx { seconds: 2.0, env: Some(&env), ..cx() };
    // Grow ends at 120 %
    let o = run("grow", &inst("grow"), &img, &end);
    let a = o.get(30, 20);
    let b = img.sample_bilinear(20.0 + 10.5 / 1.2, 20.0 + 0.5 / 1.2);
    assert!((0..3).all(|k| close(a[k], b[k], 0.02)), "{a:?} {b:?}");
    // Spin ends at 360° (identity again); half way it is upside down
    let o = run("spin", &inst("spin"), &img, &end);
    assert!(max_diff(&o, &img) < 0.02);
    let mid = FxCtx { seconds: 1.0, env: Some(&env), ..cx() };
    let o = run("spin", &inst("spin"), &img, &mid);
    let (a, b) = (o.get(10, 10), img.get(29, 29));
    assert!((0..3).all(|k| close(a[k], b[k], 0.03)), "{a:?} {b:?}");
    // Move from (−100, 0) to (0, 0): at the end identity, at the start shifted out
    assert!(max_diff(&run("move", &inst("move"), &img, &end), &img) < 1e-4);
    // burn-in text sources
    let e = inst("metadata_burnin");
    assert_eq!(text::burnin_text(&e, &end), "01:00:00:00");
    let mut e2 = e.clone();
    set(&mut e2, "source", ParamValue::Choice(1));
    assert_eq!(text::burnin_text(&e2, &end), "00:00:10:00");
    set(&mut e2, "source", ParamValue::Choice(3));
    set(&mut e2, "prefix", ParamValue::Text("FILE".into()));
    assert_eq!(text::burnin_text(&e2, &end), "FILE A001.mov");
    set(&mut e2, "source", ParamValue::Choice(4));
    assert_eq!(text::burnin_text(&e2, &mid), "FILE 24");
    // Time Format: the film formats replace the timecode of the timecode sources only
    let mut e3 = e.clone();
    set(&mut e3, "time_format", ParamValue::Choice(1));
    assert_eq!(text::burnin_text(&e3, &end), "2+08");
    set(&mut e3, "time_format", ParamValue::Choice(2));
    assert_eq!(text::burnin_text(&e3, &end), "1+00");
    set(&mut e3, "time_format", ParamValue::Choice(3));
    assert_eq!(text::burnin_text(&e3, &end), "40");
    set(&mut e3, "source", ParamValue::Choice(1));
    assert_eq!(text::burnin_text(&e3, &end), "240");
    set(&mut e3, "source", ParamValue::Choice(2));
    assert_eq!(text::burnin_text(&e3, &end), "clip", "clip name is unaffected");
    // an out-of-range choice (a newer file) clamps instead of panicking
    set(&mut e3, "source", ParamValue::Choice(0));
    set(&mut e3, "time_format", ParamValue::Choice(99));
    assert_eq!(text::burnin_text(&e3, &end), "40");
    // a project from before Time Format has no such parameter: Timecode
    let mut old = e.clone();
    old.params.remove("time_format");
    assert_eq!(text::burnin_text(&old, &end), "01:00:00:00");
}

#[test]
fn transform_shutter_override_blurs_moving_position() {
    let mut e = inst("transform");
    set(&mut e, "shutter_override", ParamValue::Bool(true));
    setf(&mut e, "shutter_angle", 180.0);
    let a = Keyframe::new(Tick::ZERO, ParamValue::Vec2(filmcraft_geom::Vec2::new(8.0, 16.0)));
    let mut b = Keyframe::new(Tick::from_seconds_f64(1.0), ParamValue::Vec2(filmcraft_geom::Vec2::new(40.0, 16.0)));
    b.interp = Interpolation::Linear;
    e.params.insert("position".into(), Param { value: ParamValue::Vec2(filmcraft_geom::Vec2::new(8.0, 16.0)), keyframes: vec![a, b] });
    let img = picture(32, 32);
    let cx = FxCtx { t: Tick::from_seconds_f64(0.5), seconds: 0.5, ..cx() };
    let sharp = {
        let mut off = e.clone();
        set(&mut off, "shutter_override", ParamValue::Bool(false));
        run("transform", &off, &img, &cx)
    };
    let blurred = run("transform", &e, &img, &cx);
    let delta = max_diff(&sharp, &blurred);
    assert!(delta > 1e-3, "shutter override left the Transform picture unchanged ({delta})");
}

#[test]
fn clone_auto_align_and_rounded_crop() {
    let img = picture(40, 20);
    let mut e = inst("clone");
    setf(&mut e, "columns", 2.0);
    let o = run("clone", &e, &img, &cx());
    // two half-size copies side by side, letterboxed vertically
    assert_eq!(o.get(10, 1)[3], 0.0);
    let (a, b) = (o.get(10, 10), o.get(30, 10));
    assert!((0..4).all(|k| close(a[k], b[k], 1e-5)));
    // Auto Align left: content moves to x = 0
    let mut layer = Image::new(20, 10);
    for y in 3..6 {
        for x in 10..14 {
            layer.px[(y * 20 + x) * 4..(y * 20 + x) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
    }
    let mut e = inst("auto_align");
    set(&mut e, "horizontal", ParamValue::Choice(1));
    set(&mut e, "vertical", ParamValue::Choice(1));
    let o = run("auto_align", &e, &layer, &cx());
    assert_eq!(o.get(0, 0)[3], 1.0);
    assert_eq!(o.get(4, 0)[3], 0.0);
    // Rounded Crop: corners are cut, the centre stays
    let o = run("rounded_crop", &inst("rounded_crop"), &picture(100, 100), &cx());
    assert_eq!(o.get(0, 0)[3], 0.0);
    assert_eq!(o.get(50, 50)[3], 1.0);
}

#[test]
fn vr_rotate_sphere_pans_exactly() {
    let img = picture(64, 32);
    let mut e = inst("vr_rotate_sphere");
    setf(&mut e, "pan", 360.0);
    assert!(max_diff(&run("vr", &e, &img, &cx()), &img) < 1e-4);
    setf(&mut e, "pan", 90.0);
    let o = run("vr", &e, &img, &cx());
    // a quarter turn is a 16-pixel horizontal shift (with wrap)
    let mut moved = 0.0f32;
    for y in 4..28 {
        for x in 0..64 {
            let a = o.get(x, y);
            let b = img.get((x + 64 - 16) % 64, y);
            let c = img.get((x + 16) % 64, y);
            moved = moved.max((0..3).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max).min((0..3).map(|k| (a[k] - c[k]).abs()).fold(0.0, f32::max)));
        }
    }
    assert!(moved < 2e-3, "{moved}");
    // VR Blur is seamless across the ±180° edge
    let mut e = inst("vr_blur");
    setf(&mut e, "blurriness", 8.0);
    let o = run("vr_blur", &e, &img, &cx());
    let seam = |i: &Image| (0..3).map(|k| (i.get(0, 16)[k] - i.get(63, 16)[k]).abs()).fold(0.0, f32::max);
    assert!(seam(&o) < seam(&img) * 0.3, "{} vs {}", seam(&o), seam(&img));
    // Plane to Sphere: the flat picture lands in front (lon 0), nothing behind
    let o = run("vr_plane_to_sphere", &inst("vr_plane_to_sphere"), &img, &cx());
    assert!(o.get(32, 16)[3] > 0.99 && o.get(0, 16)[3] == 0.0);
    // stereoscopic layouts process each half
    let mut e = inst("vr_rotate_sphere");
    setf(&mut e, "pan", 90.0);
    set(&mut e, "frame_layout", ParamValue::Choice(1));
    let o = run("vr", &e, &img, &cx());
    assert_eq!((o.w, o.h), (64, 32));
}

#[test]
fn bokeh_and_focus_blur() {
    let mut img = solid(48, 48, [0.0, 0.0, 0.0]);
    img.px[(24 * 48 + 24) * 4..(24 * 48 + 24) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let mut e = inst("bokeh_blur");
    setf(&mut e, "amount", 8.0);
    set(&mut e, "shape", ParamValue::Choice(2)); // square
    setf(&mut e, "rotation", 45.0); // axis-aligned, half-side 8/√2
    let o = run("bokeh", &e, &img, &cx());
    // the bright point becomes a square: lit at (+5, +5), dark at (+7, 0) where a disc would be lit
    assert!(o.get(29, 29)[0] > 1e-4 && o.get(31, 24)[0] < 1e-6, "{:?} {:?}", o.get(29, 29), o.get(31, 24));
    set(&mut e, "shape", ParamValue::Choice(0));
    let o = run("bokeh", &e, &img, &cx());
    assert!(o.get(31, 24)[0] > 1e-4);
    // Focus Blur: the focus point stays sharp
    let pic = picture(64, 64);
    let mut e = inst("focus_blur");
    setf(&mut e, "size", 20.0);
    setf(&mut e, "feather", 10.0);
    setf(&mut e, "amount", 20.0);
    let o = run("focus", &e, &pic, &cx());
    assert!(max_diff(&o, &pic) > 0.01);
    let (a, b) = (o.get(32, 32), pic.get(32, 32));
    assert!((0..4).all(|k| close(a[k], b[k], 1e-4)));
}

/// Bokeh Blur gathers through a kernel of whole-pixel weights (`bokeh_kernel`). It must give what
/// the mean of the bilinear taps it replaced gave (that gather, kept here), at the image's edges
/// too, for every shape, rotation and radius, and radii larger than the image (3e9: offsets past
/// `i32`, which the kernel keeps within its reach).
#[test]
fn bokeh_kernel_matches_the_bilinear_taps() {
    let img = picture(37, 23);
    for (sides, rot, rr, rings) in
        [(0u32, 0.0f32, 0.7f32, 1u32), (6, 0.35, 10.0, 10), (3, -1.3, 4.5, 5), (5, 7.0, 6.2, 7), (8, 2.0, 12.0, 12), (4, 0.0, 60.0, 12), (6, 0.3, 3e9, 12)]
    {
        let mut taps: Vec<(f32, f32)> = vec![(0.0, 0.0)];
        for ring in 1..=rings as usize {
            let rad = rr * ring as f32 / rings as f32;
            let n = (ring * 8).max(6);
            for i in 0..n {
                let th = std::f32::consts::TAU * (i as f32 + 0.5 * (ring % 2) as f32) / n as f32;
                let pr = rad * blur::poly_radius(sides, th, rot);
                taps.push((th.cos() * pr, th.sin() * pr));
            }
        }
        let kernel = bokeh_kernel(sides, rot, rr, rings);
        assert!(kernel.len() <= taps.len() * 4);
        assert!(kernel.iter().all(|c| c.0.abs() <= KERNEL_REACH && c.1.abs() <= KERNEL_REACH), "offsets past the reach");
        assert!(close(kernel.iter().map(|c| c.2).sum::<f32>(), 1.0, 1e-5));
        let mut worst = 0f32;
        for y in 0..img.h {
            for x in 0..img.w {
                let mut want = [0f32; 4];
                for &(dx, dy) in &taps {
                    let p = img.sample_bilinear_clamped(x as f32 + 0.5 + dx, y as f32 + 0.5 + dy);
                    for k in 0..4 {
                        want[k] += p[k] / taps.len() as f32;
                    }
                }
                let mut got = [0f32; 4];
                for &(dx, dy, wt) in &kernel {
                    let p = img.get_clamped(x as isize + dx as isize, y as isize + dy as isize);
                    for k in 0..4 {
                        got[k] += p[k] * wt;
                    }
                }
                worst = (0..4).map(|k| (want[k] - got[k]).abs()).fold(worst, f32::max);
            }
        }
        assert!(worst < 2e-5, "{sides} sides, {rot} rad, radius {rr}: off by {worst}");
    }
}

#[test]
fn echo_combines_operators() {
    let a = Image::filled(1, 1, [0.2, 0.4, 0.1, 1.0]);
    let b = Image::filled(1, 1, [0.6, 0.1, 0.3, 1.0]);
    let layers = vec![(a.clone(), 1.0), (b.clone(), 0.5)];
    let add = temporal::combine_echoes(&layers, 0);
    assert!(close(add.get(0, 0)[0], 0.5, 1e-6) && close(add.get(0, 0)[3], 1.0, 1e-6));
    let max = temporal::combine_echoes(&layers, 1);
    assert!(close(max.get(0, 0)[0], 0.3, 1e-6) && close(max.get(0, 0)[1], 0.4, 1e-6));
    let back = temporal::combine_echoes(&layers, 4);
    assert_eq!(back.get(0, 0), a.get(0, 0), "the current frame stays in front");
}

/// A clip environment over a synthetic moving picture (for the analysis effects).
#[derive(Clone, Copy)]
struct ClipEnv {
    w: usize,
    h: usize,
    fps: f64,
    secs: f64,
    now: f64,
    key: u64,
    seq: (u32, u32),
    pic: fn(f64, f64, f64) -> [f32; 3],
}
impl ClipEnv {
    fn render(&self, t: f64, scale: f32) -> Image {
        let (w, h) = (((self.w as f32 * scale).round() as usize).max(1), ((self.h as f32 * scale).round() as usize).max(1));
        let k = self.w as f64 / w as f64;
        let mut img = Image::new(w, h);
        img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let c = (self.pic)((x as f64 + 0.5) * k, (y as f64 + 0.5) * k, t);
                row[x * 4..x * 4 + 4].copy_from_slice(&[c[0], c[1], c[2], 1.0]);
            }
        });
        img
    }
}
impl FxEnv for ClipEnv {
    fn frame(&self, dt: f64, _: &EffectInstance) -> Option<Image> {
        Some(self.render(((self.now + dt) * self.fps).round() / self.fps, 1.0))
    }
    fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
        Some(self.render(((self.now + dt) * self.fps).round() / self.fps, scale))
    }
    fn track(&self, _: usize) -> Option<Image> {
        None
    }
    fn layer_to_output(&self) -> Affine {
        Affine::IDENTITY
    }
    fn clip_seconds(&self) -> f64 {
        self.secs
    }
    fn clip_offset(&self) -> f64 {
        self.now
    }
    fn frame_rate(&self) -> f64 {
        self.fps
    }
    fn media_timecode(&self) -> String {
        String::new()
    }
    fn file_name(&self) -> String {
        String::new()
    }
    fn sequence_name(&self) -> String {
        String::new()
    }
    fn sequence_size(&self) -> (u32, u32) {
        self.seq
    }
    fn source_size(&self) -> (u32, u32) {
        (self.w as u32, self.h as u32)
    }
    fn clip_key(&self) -> u64 {
        self.key
    }
}

fn texture(x: f64, y: f64) -> [f32; 3] {
    let v = 0.5 + 0.45 * fbm(x as f32 / 9.0, y as f32 / 9.0, 0.3, 4.0, 11);
    let l = filmcraft_color::srgb_to_linear(v.clamp(0.0, 1.0));
    [l, l, l]
}
/// Camera jitter at time t: a few pixels, changing every frame.
fn jitter(t: f64) -> (f64, f64) {
    let f = (t * 24.0).round() as i64;
    ((hash01(f, 0, 0, 3) as f64 - 0.5) * 8.0, (hash01(f, 1, 0, 3) as f64 - 0.5) * 8.0)
}
fn shaky(x: f64, y: f64, t: f64) -> [f32; 3] {
    let (dx, dy) = jitter(t);
    texture(x + dx, y + dy)
}

#[test]
fn posterize_time_and_echo_read_other_frames() {
    fn moving(x: f64, _y: f64, t: f64) -> [f32; 3] {
        let v = if (x - t * 100.0).abs() < 4.0 { 1.0 } else { 0.0 };
        [v, v, v]
    }
    let mk = |now: f64| ClipEnv { w: 64, h: 8, fps: 24.0, secs: 1.0, now, key: 77, seq: (64, 8), pic: moving };
    // 12 fps: frames 0.0 and 1/24 show the same picture; 2/24 is new
    let e = inst("posterize_time");
    let at = |now: f64| {
        let env = mk(now);
        let mut img = env.render(now, 1.0);
        crate::effects::apply(&mut img, &e, &FxCtx { seconds: now, env: Some(&env), ..cx() });
        img
    };
    assert_eq!(at(0.0).px, at(1.0 / 24.0).px);
    assert_ne!(at(0.0).px, at(2.0 / 24.0).px);
    // Echo (one echo a frame back, Add): two bars
    let env = mk(0.5);
    let mut img = env.render(0.5, 1.0);
    let mut e = inst("echo");
    setf(&mut e, "time", -0.1);
    setf(&mut e, "decay", 0.5);
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    assert!(close(img.get(50, 4)[0], 1.0, 1e-5), "current bar {:?}", img.get(50, 4));
    assert!(close(img.get(40, 4)[0], 0.5, 1e-5), "echo bar {:?}", img.get(40, 4));
}

#[test]
fn warp_stabilizer_removes_camera_jitter() {
    let (w, h) = (192, 128);
    let mk = |now: f64| ClipEnv { w, h, fps: 24.0, secs: 1.0, now, key: 0xC0FFEE, seq: (w as u32, h as u32), pic: shaky };
    let mut e = inst("warp_stabilizer");
    set(&mut e, "result", ParamValue::Choice(1)); // No Motion
    set(&mut e, "framing", ParamValue::Choice(0)); // Stabilize Only
    let frames: Vec<(Image, Image)> = [3usize, 9, 15, 21]
        .iter()
        .map(|&f| {
            let now = f as f64 / 24.0;
            let env = mk(now);
            let raw = env.render(now, 1.0);
            let mut st = raw.clone();
            crate::effects::apply(&mut st, &e, &FxCtx { seconds: now, env: Some(&env), ..cx() });
            (raw, st)
        })
        .collect();
    // compare the interior of every pair of frames: stabilised frames agree, raw ones don't
    let interior = |a: &Image, b: &Image| {
        let mut s = 0.0f64;
        let mut n = 0;
        for y in 24..h - 24 {
            for x in 24..w - 24 {
                s += (a.get(x, y)[0] - b.get(x, y)[0]).abs() as f64;
                n += 1;
            }
        }
        s / n as f64
    };
    let (mut raw_err, mut st_err) = (0.0, 0.0);
    for i in 1..frames.len() {
        raw_err += interior(&frames[0].0, &frames[i].0);
        st_err += interior(&frames[0].1, &frames[i].1);
    }
    assert!(st_err < raw_err * 0.25, "stabilised {st_err} vs raw {raw_err}");
    // Auto-scale framing hides the borders
    set(&mut e, "framing", ParamValue::Choice(2));
    let env = mk(9.0 / 24.0);
    let mut st = env.render(9.0 / 24.0, 1.0);
    crate::effects::apply(&mut st, &e, &FxCtx { seconds: 9.0 / 24.0, env: Some(&env), ..cx() });
    assert!(st.px.as_chunks::<4>().0.iter().all(|p| p[3] > 0.99), "auto-scale leaves no border");
    // the path cache is reused
    assert!(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_some());
}

/// #1381: the stabilizer's analysis kept the pyramid of every frame of the clip until all steps
/// were known, so a long clip took tens of gigabytes. It now works through the clip a block at a
/// time and gives the same steps whatever the block size.
mod stabilizer_analysis {
    use super::super::temporal::{ANALYSIS_BLOCK, chunked_steps};
    use filmcraft_geom::Affine;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A decoded frame that counts how many exist at once.
    struct Frame<'a> {
        id: usize,
        w: usize,
        live: &'a AtomicUsize,
        most: &'a AtomicUsize,
    }
    impl<'a> Frame<'a> {
        fn new(id: usize, w: usize, live: &'a AtomicUsize, most: &'a AtomicUsize) -> Self {
            most.fetch_max(live.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            Frame { id, w, live, most }
        }
    }
    impl Drop for Frame<'_> {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::SeqCst);
            let _ = self.most;
        }
    }

    /// Steps of an `n`-frame clip where frames in `missing` can't be read and frames from
    /// `narrow_from` on are narrower. Returns the steps, the size, and the most frames alive at once.
    fn run(n: usize, block: usize, missing: &[usize], narrow_from: usize) -> (Option<(Vec<Affine>, (usize, usize))>, usize) {
        let (live, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let r = chunked_steps(
            n,
            block,
            |k| (!missing.contains(&k)).then(|| Frame::new(k, if k >= narrow_from { 30 } else { 40 }, &live, &most)),
            |f: &Frame| (f.w, 10 + f.w),
            // a step that tells which two frames it joins
            |a: &Frame, b: &Frame, d| Affine::translate((a.id * 1000 + b.id) as f64, (d.0 * 7 + d.1) as f64),
            || false,
        );
        assert_eq!(live.load(Ordering::SeqCst), 0, "every frame is dropped");
        (r, most.load(Ordering::SeqCst))
    }

    #[test]
    fn the_steps_do_not_depend_on_the_block_size() {
        let (reference, _) = run(37, 1000, &[], 1000);
        let (steps, size) = reference.unwrap();
        assert_eq!((steps.len(), size), (36, (40, 50)));
        for block in [1, 2, 3, 5, 8, 36, 37, 38] {
            let (r, _) = run(37, block, &[], 1000);
            let (s, d) = r.unwrap();
            assert_eq!(d, size, "block {block}");
            assert_eq!(s.len(), steps.len(), "block {block}");
            assert!(s.iter().zip(&steps).all(|(a, b)| (a.e - b.e).abs() < 1e-12 && (a.f - b.f).abs() < 1e-12), "block {block}");
        }
    }

    #[test]
    fn unreadable_and_resized_frames_give_identity_steps_and_the_first_size_is_used() {
        // frames 0..=2 can't be read, so the size comes from frame 3; 6 is unreadable too; from
        // frame 8 on the frames are narrower than their neighbour
        let missing = [0, 1, 2, 6];
        for block in [1, 3, 4, 100] {
            let (r, _) = run(12, block, &missing, 8);
            let (steps, size) = r.unwrap();
            assert_eq!(size, (40, 50), "block {block}");
            assert_eq!(steps.len(), 11);
            let identity: Vec<bool> = steps.iter().map(|s| s.e == 0.0 && s.f == 0.0).collect();
            // steps 0..=2 touch an unreadable frame, 3 and 4 are real, 5 and 6 touch frame 6, 7 joins
            // frames of different widths, 8..=10 are real again
            assert_eq!(identity, [true, true, true, false, false, true, true, true, false, false, false], "block {block}: {identity:?}");
            assert_eq!(steps[3].e, 3004.0, "block {block}");
        }
    }

    #[test]
    fn a_clip_with_no_readable_frame_has_no_analysis() {
        let (r, _) = run(5, 2, &[0, 1, 2, 3, 4], 100);
        assert!(r.is_none());
    }

    #[test]
    fn only_a_block_of_frames_is_alive_at_once() {
        let (r, most) = run(2_000, ANALYSIS_BLOCK, &[], 100_000);
        assert_eq!(r.unwrap().0.len(), 1_999);
        // the block being tracked, the one being read meanwhile and the frame carried over
        assert!(most <= 2 * ANALYSIS_BLOCK + 1, "{most} frames alive at once for a block of {ANALYSIS_BLOCK}");
        // reading every frame first, as the analysis did, would have held all of them
        let (_, all) = run(300, 300, &[], 100_000);
        assert!(all > 250, "{all}");
    }

    #[test]
    fn cancelling_stops_the_analysis() {
        let calls = AtomicUsize::new(0);
        let r = chunked_steps(1_000, 10, Some, |_: &usize| (1, 1), |_: &usize, _: &usize, _| Affine::IDENTITY, || calls.fetch_add(1, Ordering::SeqCst) >= 12);
        assert!(r.is_none());
    }

    /// The frames of a clip come from one decoder. Asked for a block of them at once, in any
    /// order, it went back to the keyframe again and again: a 4-second 4K HEVC clip decoded 4,756
    /// samples for its 244 frames and took 136 s. They are asked for one at a time, in order.
    #[test]
    fn frames_are_read_one_at_a_time_in_order() {
        let order = std::sync::Mutex::new(Vec::new());
        let (busy, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let r = chunked_steps(
            300,
            ANALYSIS_BLOCK,
            |k| {
                most.fetch_max(busy.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_micros(200));
                order.lock().unwrap().push(k);
                busy.fetch_sub(1, Ordering::SeqCst);
                Some(k)
            },
            |_: &usize| (1, 1),
            |a: &usize, b: &usize, _| Affine::translate((a * 1000 + b) as f64, 0.0),
            || false,
        );
        let steps = r.unwrap().0;
        assert_eq!(*order.lock().unwrap(), (0..300).collect::<Vec<_>>(), "frames read in order");
        assert_eq!(most.load(Ordering::SeqCst), 1, "one frame read at a time");
        assert!(steps.iter().enumerate().all(|(i, s)| s.e == (i * 1000 + i + 1) as f64), "each step joins its two frames");
    }

    /// A cancelled analysis keeps what it did: the next request goes on from there instead of
    /// starting the clip again (scrubbing cancels frame requests all the time, so it never ended).
    #[test]
    fn a_cancelled_analysis_goes_on_where_it_stopped() {
        use super::super::temporal::Progress;
        let reads = AtomicUsize::new(0);
        let decode = |k: usize| {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(k)
        };
        let step = |a: &usize, b: &usize, _| Affine::translate((a * 1000 + b) as f64, 0.0);
        let mut p = Progress::default();
        assert!(!p.advance(500, 16, decode, |_: &usize| (1, 1), step, || reads.load(Ordering::SeqCst) >= 200), "cancelled");
        let read_before = reads.load(Ordering::SeqCst);
        assert!((150..=232).contains(&read_before), "{read_before}");
        assert!(p.advance(500, 16, decode, |_: &usize| (1, 1), step, || false), "finished");
        // only the block being read when it stopped and the frame before it are read again
        assert!(reads.load(Ordering::SeqCst) <= 500 + 16 + 1, "{} reads for 500 frames", reads.load(Ordering::SeqCst));
        let (steps, size) = p.finished().unwrap();
        assert_eq!(size, (1, 1));
        assert_eq!(steps.len(), 499);
        assert!(steps.iter().enumerate().all(|(i, s)| s.e == (i * 1000 + i + 1) as f64), "the same steps as without the stop");
    }

    /// Scrubbing cancels a request after a few frames: each one still moves the analysis on, or
    /// it would never get through a block and never finish.
    #[test]
    fn requests_cancelled_after_a_few_frames_still_finish_the_analysis() {
        use super::super::temporal::Progress;
        let reads = AtomicUsize::new(0);
        let decode = |k: usize| {
            reads.fetch_add(1, Ordering::SeqCst);
            Some(k)
        };
        let step = |a: &usize, b: &usize, _| Affine::translate((a * 1000 + b) as f64, 0.0);
        let mut p = Progress::default();
        let mut requests = 0;
        loop {
            requests += 1;
            assert!(requests <= 200, "500 frames not analysed after 200 requests that each read 5 frames");
            let start = reads.load(Ordering::SeqCst);
            if p.advance(500, ANALYSIS_BLOCK, decode, |_: &usize| (1, 1), step, || reads.load(Ordering::SeqCst) >= start + 5) {
                break;
            }
        }
        let (steps, _) = p.finished().unwrap();
        assert_eq!(steps.len(), 499);
        assert!(steps.iter().enumerate().all(|(i, s)| s.e == (i * 1000 + i + 1) as f64), "the same steps as in one go");
    }
}

/// A clip environment that counts the source frames it hands out, and sets the flag it holds
/// once it has handed out that many.
struct CountingEnv<'a>(ClipEnv, &'a std::sync::atomic::AtomicUsize, Option<(usize, Arc<std::sync::atomic::AtomicBool>)>);
impl FxEnv for CountingEnv<'_> {
    fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
        self.0.frame(dt, upto)
    }
    fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
        let read = self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if let Some((at, flag)) = &self.2
            && read >= *at
        {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.0.source_frame(dt, scale)
    }
    fn track(&self, i: usize) -> Option<Image> {
        self.0.track(i)
    }
    fn layer_to_output(&self) -> Affine {
        self.0.layer_to_output()
    }
    fn clip_seconds(&self) -> f64 {
        self.0.clip_seconds()
    }
    fn clip_offset(&self) -> f64 {
        self.0.clip_offset()
    }
    fn frame_rate(&self) -> f64 {
        self.0.frame_rate()
    }
    fn media_timecode(&self) -> String {
        String::new()
    }
    fn file_name(&self) -> String {
        String::new()
    }
    fn sequence_name(&self) -> String {
        String::new()
    }
    fn sequence_size(&self) -> (u32, u32) {
        self.0.sequence_size()
    }
    fn source_size(&self) -> (u32, u32) {
        self.0.source_size()
    }
    fn clip_key(&self) -> u64 {
        self.0.clip_key()
    }
}

/// An export renders the frames of a batch on every rayon worker, and each of them found no
/// analysis yet and made its own: 12 analyses of the same clip at once on a 12-thread machine,
/// all reading frames from the one decoder. One analysis serves them all, and the frames waiting
/// for it must not keep it from finishing (a worker that waits while holding part of the
/// analysis' parallel work would wait forever, see #2276).
#[test]
fn frames_rendered_together_share_one_analysis() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (w, h) = (96, 64);
    let reads = AtomicUsize::new(0);
    let e = inst("warp_stabilizer");
    let n = 48; // 2 s at 24 fps
    let frames = rayon::current_num_threads().max(4) * 3;
    (0..frames).into_par_iter().for_each(|i| {
        let now = (i % n) as f64 / 24.0;
        let env = CountingEnv(ClipEnv { w, h, fps: 24.0, secs: 2.0, now, key: 0x5_1F11_6417, seq: (w as u32, h as u32), pic: shaky }, &reads, None);
        let mut img = env.0.render(now, 1.0);
        crate::effects::apply(&mut img, &e, &FxCtx { seconds: now, env: Some(&env), ..cx() });
    });
    assert_eq!(reads.load(Ordering::SeqCst), n, "each frame of the clip read once for {frames} rendered frames");
}

/// A nested sequence's frames are rendered with its clips' effects: an analysis reading them
/// asks for the analysis of a stabilised clip inside, which must not wait for the analysis that
/// is reading it.
#[test]
fn an_analysis_can_read_frames_that_need_another_analysis() {
    struct Nested(ClipEnv);
    impl FxEnv for Nested {
        fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
            self.0.frame(dt, upto)
        }
        fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
            // the clip inside the nested sequence, stabilised too
            let inner = ClipEnv { key: 0x1_4E57_ED02, now: self.0.now + dt, ..self.0 };
            stabilizer_path(&inner, 0.0, filmcraft_project::TrackMethod::Position, false)?;
            self.0.source_frame(dt, scale)
        }
        fn track(&self, i: usize) -> Option<Image> {
            self.0.track(i)
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            self.0.clip_seconds()
        }
        fn clip_offset(&self) -> f64 {
            self.0.clip_offset()
        }
        fn frame_rate(&self) -> f64 {
            self.0.frame_rate()
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            self.0.sequence_size()
        }
        fn source_size(&self) -> (u32, u32) {
            self.0.source_size()
        }
        fn clip_key(&self) -> u64 {
            self.0.clip_key()
        }
    }
    let env = Nested(ClipEnv { w: 64, h: 48, fps: 24.0, secs: 1.0, now: 0.0, key: 0x1_4E57_ED01, seq: (64, 48), pic: shaky });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_some());
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(60)), Ok(true), "the outer analysis finishes");
}

/// A panic in the analysis of a clip inside a nested sequence loses that analysis, not the one
/// reading the nested sequence's frames. The inner analysis runs on the outer one's thread (not
/// through the analysis pool's guard), so it needs a guard of its own.
#[test]
fn a_panicking_nested_analysis_loses_only_itself() {
    struct Inner(ClipEnv);
    impl FxEnv for Inner {
        fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
            self.0.frame(dt, upto)
        }
        fn source_frame(&self, _dt: f64, _scale: f32) -> Option<Image> {
            panic!("decoder bug");
        }
        fn track(&self, i: usize) -> Option<Image> {
            self.0.track(i)
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            self.0.clip_seconds()
        }
        fn clip_offset(&self) -> f64 {
            self.0.clip_offset()
        }
        fn frame_rate(&self) -> f64 {
            self.0.frame_rate()
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            self.0.sequence_size()
        }
        fn source_size(&self) -> (u32, u32) {
            self.0.source_size()
        }
        fn clip_key(&self) -> u64 {
            self.0.clip_key()
        }
    }
    struct Nested(ClipEnv);
    impl FxEnv for Nested {
        fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
            self.0.frame(dt, upto)
        }
        fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
            // the clip inside the nested sequence, stabilised too, whose decoder panics
            let inner = Inner(ClipEnv { key: 0xBAD_0E57_ED02, now: self.0.now + dt, ..self.0 });
            let _ = stabilizer_path(&inner, 0.0, filmcraft_project::TrackMethod::Position, false);
            self.0.source_frame(dt, scale)
        }
        fn track(&self, i: usize) -> Option<Image> {
            self.0.track(i)
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            self.0.clip_seconds()
        }
        fn clip_offset(&self) -> f64 {
            self.0.clip_offset()
        }
        fn frame_rate(&self) -> f64 {
            self.0.frame_rate()
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            self.0.sequence_size()
        }
        fn source_size(&self) -> (u32, u32) {
            self.0.source_size()
        }
        fn clip_key(&self) -> u64 {
            self.0.clip_key()
        }
    }
    let env = Nested(ClipEnv { w: 64, h: 48, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBAD_0E57_ED01, seq: (64, 48), pic: shaky });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_some());
    });
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(60)), Ok(true), "the outer analysis finishes");
}

/// A panic in an analysis loses the analysis, not the frame that asked, and doesn't leave later
/// requests waiting for it.
#[test]
fn a_panicking_analysis_leaves_the_next_request_free() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Panics<'a>(CountingEnv<'a>, &'a AtomicBool);
    impl FxEnv for Panics<'_> {
        fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
            self.0.frame(dt, upto)
        }
        fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
            if self.1.load(Ordering::SeqCst) {
                panic!("decoder bug");
            }
            self.0.source_frame(dt, scale)
        }
        fn track(&self, i: usize) -> Option<Image> {
            self.0.track(i)
        }
        fn layer_to_output(&self) -> Affine {
            Affine::IDENTITY
        }
        fn clip_seconds(&self) -> f64 {
            self.0.clip_seconds()
        }
        fn clip_offset(&self) -> f64 {
            self.0.clip_offset()
        }
        fn frame_rate(&self) -> f64 {
            self.0.frame_rate()
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            self.0.sequence_size()
        }
        fn source_size(&self) -> (u32, u32) {
            self.0.source_size()
        }
        fn clip_key(&self) -> u64 {
            self.0.clip_key()
        }
    }
    let reads = AtomicUsize::new(0);
    let panics = AtomicBool::new(true);
    let clip = ClipEnv { w: 64, h: 48, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBAD_F00D, seq: (64, 48), pic: shaky };
    let env = Panics(CountingEnv(clip, &reads, None), &panics);
    assert!(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_none(), "no path, no panic");
    panics.store(false, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let _ = tx.send(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_some());
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(60)), Ok(true), "the next request analyses the clip");
    });
}

/// A request that is cancelled stops waiting (and doesn't stabilise its frame), and what the
/// analysis did meanwhile serves the next request: scrubbing cancels frame requests all the time,
/// and an analysis that started over each time never finished.
#[test]
fn a_cancelled_request_leaves_the_analysis_to_the_next() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let reads = AtomicUsize::new(0);
    let stop = Arc::new(AtomicBool::new(false));
    let clip = ClipEnv { w: 64, h: 48, fps: 24.0, secs: 10.0, now: 0.0, key: 0xCA_4CE1, seq: (64, 48), pic: shaky };
    // cancelled after 120 of its 240 frames
    let env = CountingEnv(clip, &reads, Some((120, stop.clone())));
    let r = filmcraft_media::cancel::with_cancel(&stop, || stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false));
    let first = reads.load(Ordering::SeqCst);
    // the analysis sees the cancel before its next frame, however quickly frames are read
    assert_eq!(first, 120, "stopped after {first} reads");
    assert!(r.is_none(), "a cancelled request gets no path");
    let env = CountingEnv(clip, &reads, None);
    assert!(stabilizer_path(&env, 0.0, filmcraft_project::TrackMethod::Position, false).is_some());
    let most = 240 + super::temporal::ANALYSIS_BLOCK + 1;
    assert!(reads.load(Ordering::SeqCst) <= most, "{} reads for 240 frames", reads.load(Ordering::SeqCst));
}

#[test]
fn auto_reframe_follows_the_subject() {
    fn subject(x: f64, y: f64, _t: f64) -> [f32; 3] {
        // a textured blob on the right third of a flat frame
        let d = ((x - 150.0).powi(2) + (y - 45.0).powi(2)).sqrt();
        if d < 20.0 { texture(x, y) } else { [0.2, 0.2, 0.2] }
    }
    // 16:9 source in a 9:16 sequence → zoom to fill the height and pan to the subject
    let env = ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key: 0xBEEF, seq: (90, 160), pic: subject };
    let mut img = env.render(0.5, 1.0);
    crate::effects::apply(&mut img, &inst("auto_reframe"), &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    // the layer centre now shows the subject side of the frame (texture, not the flat grey)
    let c = img.get(80, 45);
    assert!((c[0] - 0.2).abs() > 1e-3 || (img.get(85, 40)[0] - 0.2).abs() > 1e-3, "{c:?}");
    // same aspect → nothing to do
    let env = ClipEnv { seq: (160, 90), key: 0xBEF0, ..env };
    let raw = env.render(0.5, 1.0);
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &inst("auto_reframe"), &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    assert_eq!(img.px, raw.px);
}

// ------------------------------------------------------------------ through the compositor

mod pipeline {
    use super::*;
    use crate::{RenderOptions, SourceMap, render_sequence};
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{DemoScene, Generator, MediaSource, SharedSource};
    use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

    fn add(p: &mut Project, map: &mut SourceMap, g: GeneratorSource) -> ItemId {
        let info = g.info().clone();
        let generator = g.generator.clone();
        let id = p.add_item(
            &info.name.clone(),
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(generator),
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
        map.0.insert(id, Arc::new(g) as SharedSource);
        id
    }

    fn place(p: &mut Project, seq: ItemId, track: usize, item: ItemId, fx: Vec<EffectInstance>) {
        let r = FrameRate::FPS_24;
        let mut ti = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(48)), r).unwrap();
        ti.scale_to_frame = true;
        for (i, e) in fx.into_iter().enumerate() {
            ti.effects.insert(i, e);
        }
        p.sequence_mut(seq).unwrap().video_tracks[track].items.push(ti);
    }

    #[test]
    fn temporal_and_track_effects_render_through_the_sequence() {
        let mut p = Project::new("vfx");
        let mut map = SourceMap::default();
        let ocean = add(&mut p, &mut map, GeneratorSource::demo(DemoScene::OceanSunset));
        let white = add(
            &mut p,
            &mut map,
            GeneratorSource::new(Generator::ColorMatte { color: [1.0, 1.0, 1.0, 1.0] }, 64, 36, FrameRate::FPS_24, Tick(10 * TICKS_PER_SECOND)),
        );
        let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 36, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 0, None);
        let mut pt = inst("posterize_time");
        setf(&mut pt, "rate", 6.0);
        place(&mut p, seq, 0, ocean, vec![pt]);
        let r = FrameRate::FPS_24;
        let a = render_sequence(&p, seq, r.tick_of(1), RenderOptions::default(), &map);
        let b = render_sequence(&p, seq, r.tick_of(3), RenderOptions::default(), &map);
        assert_eq!(a.px, b.px, "frames 1 and 3 share the 6 fps frame");
        let c0 = render_sequence(&p, seq, r.tick_of(0), RenderOptions::default(), &map);
        assert_eq!(a.px, c0.px);
        // Track Matte Key on V2 (white) using V1's luma
        let mut tm = inst("track_matte");
        set(&mut tm, "matte", ParamValue::Choice(1));
        set(&mut tm, "composite", ParamValue::Choice(1));
        place(&mut p, seq, 1, white, vec![tm]);
        let img = render_sequence(&p, seq, r.tick_of(0), RenderOptions::default(), &map);
        assert!(img.px.iter().all(|v| v.is_finite()));
        assert!(max_diff(&img, &c0) > 1e-3, "the matted white layer shows over V1");
        // Echo through the compositor stays finite and differs from the plain frame
        let mut p2 = Project::new("echo");
        let mut map2 = SourceMap::default();
        let ocean2 = add(&mut p2, &mut map2, GeneratorSource::demo(DemoScene::OceanSunset));
        let seq2 = p2.new_sequence("s", SequenceSettings { width: 64, height: 36, frame_rate: FrameRate::FPS_24, ..Default::default() }, 1, 0, None);
        let mut echo = inst("echo");
        setf(&mut echo, "time", -0.5);
        setf(&mut echo, "count", 2.0);
        set(&mut echo, "operator", ParamValue::Choice(6));
        place(&mut p2, seq2, 0, ocean2, vec![echo]);
        let e = render_sequence(&p2, seq2, r.tick_of(30), RenderOptions::default(), &map2);
        assert!(e.px.iter().all(|v| v.is_finite()));
    }
}

#[test]
fn transform_shutter_uses_the_sequence_frame_rate_without_env() {
    // An adjustment layer has no env: the shutter must still span one 60 fps frame at 360°, so
    // the frames just before the motion starts and just after it ends stay sharp (#1088).
    let mut e = inst("transform");
    set(&mut e, "shutter_override", ParamValue::Bool(true));
    setf(&mut e, "shutter_angle", 360.0);
    let mut a = Keyframe::new(Tick::from_seconds_f64(1.0), ParamValue::Vec2(filmcraft_geom::Vec2::new(8.0, 16.0)));
    a.interp = Interpolation::Linear;
    let mut b = Keyframe::new(Tick::from_seconds_f64(2.0), ParamValue::Vec2(filmcraft_geom::Vec2::new(40.0, 16.0)));
    b.interp = Interpolation::Linear;
    e.params.insert("position".into(), Param { value: ParamValue::Vec2(filmcraft_geom::Vec2::new(8.0, 16.0)), keyframes: vec![a, b] });
    let img = picture(32, 32);
    let mut off = e.clone();
    set(&mut off, "shutter_override", ParamValue::Bool(false));
    let delta = |frame: i32| {
        let s = f64::from(frame) / 60.0;
        let cx = FxCtx { t: Tick::from_seconds_f64(s), seconds: s, frame_rate: 60.0, ..cx() };
        max_diff(&run("transform", &off, &img, &cx), &run("transform", &e, &img, &cx))
    };
    for frame in [59, 121] {
        assert!(delta(frame) < 1e-4, "frame {frame} is blurred outside the motion ({})", delta(frame));
    }
    for frame in [60, 90, 120] {
        assert!(delta(frame) > 1e-3, "frame {frame} moves but is sharp");
    }
}

/// The corrections of an analysed path are worked out once per set of settings, not for every
/// rendered frame: smoothing the whole path took 0.8 ms per frame for a 30 s clip, 7 ms for 2
/// minutes and 15 ms for 10 minutes.
mod stabilizer_corrections_cache {
    use super::super::temporal::{CorrectedCache, StabilizerPath, corrections, cover_scale};
    use filmcraft_geom::Affine;
    use std::sync::Arc;

    fn path(n: usize, seed: usize) -> Arc<StabilizerPath> {
        // a shaky path: small steps with a drift and some turning, so the borders do get exposed
        let steps = (0..n - 1)
            .map(|k| {
                let j = (k * 7919 + seed) % 13;
                Affine::translate(j as f64 * 0.4 - 2.0, ((k * 104_729 + seed) % 11) as f64 * 0.3 - 1.4)
            })
            .collect();
        Arc::new(StabilizerPath { w: 480, h: 270, steps, fps: 30.0 })
    }

    #[test]
    fn the_same_path_and_settings_are_worked_out_once_and_match_the_direct_result() {
        let p = path(400, 1);
        let cache = CorrectedCache::default();
        let a = cache.get(&p, 15.0, false, false);
        let b = cache.get(&p, 15.0, false, false);
        assert!(Arc::ptr_eq(&a, &b), "a second frame reuses the first frame's corrections");
        let direct = corrections(&p, 15.0, false, false);
        assert_eq!(a.corr.len(), direct.len());
        assert!(a.corr.iter().zip(&direct).all(|(x, y)| (x.a, x.b, x.c, x.d, x.e, x.f) == (y.a, y.b, y.c, y.d, y.e, y.f)), "same numbers as `corrections`");
    }

    #[test]
    fn other_settings_or_another_path_get_their_own_corrections() {
        let p = path(300, 2);
        let cache = CorrectedCache::default();
        let base = cache.get(&p, 15.0, false, false);
        for other in [
            cache.get(&p, 16.0, false, false),
            cache.get(&p, 15.0, true, false),
            cache.get(&p, 15.0, false, true),
            cache.get(&path(300, 2), 15.0, false, false),
        ] {
            assert!(!Arc::ptr_eq(&base, &other));
        }
        assert!(Arc::ptr_eq(&base, &cache.get(&p, 15.0, false, false)), "and the first set is still there");
    }

    #[test]
    fn the_worst_border_matches_a_direct_scan_for_each_zoom_limit() {
        let p = path(500, 3);
        let c = CorrectedCache::default().get(&p, 4.0, false, false);
        for max in [1.0, 1.2, 1.5, 4.0] {
            let direct = c.corr.iter().map(|x| cover_scale(x, 480.0, 270.0, max)).fold(1.0, f64::max);
            assert_eq!(c.worst_cover(480.0, 270.0, max), direct, "max {max}");
            assert_eq!(c.worst_cover(480.0, 270.0, max), direct, "max {max}, again");
        }
        assert!(c.worst_cover(480.0, 270.0, 4.0) > 1.0, "the test path does expose borders");
    }

    #[test]
    fn an_animated_smoothness_does_not_grow_the_cache_without_bound() {
        let p = path(120, 4);
        let cache = CorrectedCache::default();
        for k in 0..100 {
            let smooth = 5.0 + k as f64 * 0.1;
            let c = cache.get(&p, smooth, false, false);
            let direct = corrections(&p, smooth, false, false);
            assert_eq!(c.corr[60].e, direct[60].e, "smooth {smooth}");
        }
    }
}

/// Hostile project values must finish in bounded time (each case is a few seconds of CPU at worst).
mod hostile_work {
    use super::super::temporal::{StabilizerPath, corrections};
    use super::*;
    use filmcraft_geom::Affine;
    use std::time::{Duration, Instant};

    fn finishes_quickly(id: &str, e: &EffectInstance, c: &FxCtx) {
        let img = solid(64, 48, [0.1, 0.1, 0.1]);
        let t = Instant::now();
        let o = run(id, e, &img, c);
        assert!(t.elapsed() < Duration::from_secs(20), "{id} took {:?}", t.elapsed());
        assert!(o.px.iter().all(|v| v.is_finite()), "{id}");
    }

    #[test]
    fn lightning_with_huge_width_and_branching() {
        let mut e = inst("lightning");
        setf(&mut e, "width", 1e9);
        setf(&mut e, "branching", 1e9);
        setf(&mut e, "segments", 100.0);
        setf(&mut e, "detail", 6.0);
        finishes_quickly("lightning", &e, &cx());
    }

    #[test]
    fn write_on_with_a_stationary_brush_and_a_long_history() {
        let mut e = inst("write_on");
        setf(&mut e, "spacing", 0.001);
        setf(&mut e, "size", 4000.0);
        let c = FxCtx { t: Tick::from_seconds_f64(600.0), seconds: 600.0, ..cx() };
        finishes_quickly("write_on", &e, &c);
    }

    #[test]
    fn simple_text_with_an_enormous_size_is_skipped_not_allocated() {
        let mut e = inst("simple_text");
        set(&mut e, "text", ParamValue::Text("Wide text".into()));
        setf(&mut e, "size", 1e7);
        let img = solid(64, 48, [0.1, 0.1, 0.1]);
        assert_eq!(run("simple_text", &e, &img, &cx()), img);
    }

    #[test]
    fn write_on_with_a_long_off_canvas_path_is_bounded() {
        use filmcraft_project::{Interpolation, Keyframe};
        let mut e = inst("write_on");
        setf(&mut e, "spacing", 0.001);
        setf(&mut e, "size", 2.0);
        let key = |t: f64, x: f64| Keyframe {
            time: Tick::from_seconds_f64(t),
            value: ParamValue::Vec2(Vec2::new(x, -1e7)),
            interp: Interpolation::Linear,
            out_influence: 1.0 / 3.0,
            in_influence: 1.0 / 3.0,
        };
        e.params.get_mut("brush").unwrap().keyframes = vec![key(0.0, -1e7), key(20.0, 1e7)];
        let c = FxCtx { t: Tick::from_seconds_f64(20.0), seconds: 20.0, ..cx() };
        finishes_quickly("write_on", &e, &c);
    }

    #[test]
    fn simple_text_at_a_huge_position_is_skipped_not_overflowed() {
        let img = solid(64, 48, [0.1, 0.1, 0.1]);
        for pos in [1e10, -1e10, 3e9] {
            let mut e = inst("simple_text");
            set(&mut e, "text", ParamValue::Text("Hi".into()));
            set(&mut e, "position", ParamValue::Vec2(Vec2::new(pos, pos)));
            assert_eq!(run("simple_text", &e, &img, &cx()), img, "position {pos}");
        }
    }

    #[test]
    fn stabilizer_with_a_nan_smoothness_stays_finite() {
        let path = StabilizerPath { w: 8, h: 8, steps: vec![Affine::translate(1.0, 0.5); 5], fps: 24.0 };
        for a in corrections(&path, f64::NAN, false, false) {
            assert!([a.a, a.b, a.c, a.d, a.e, a.f].iter().all(|v| v.is_finite()), "{a:?}");
        }
    }

    #[test]
    fn stabilizer_smoothing_radius_is_bounded() {
        let path = StabilizerPath { w: 8, h: 8, steps: vec![Affine::IDENTITY; 3], fps: 24.0 };
        let t = Instant::now();
        let c = corrections(&path, 1e12, false, false);
        assert_eq!(c.len(), 4);
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }
}

#[test]
fn extreme_long_shadow_and_glint_lengths_finish() {
    let mut img = Image::new(16, 16);
    img.px[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    // an infinite Long Shadow length used to keep its doubling loop running forever
    for len in [f64::INFINITY, f64::MAX, 1e30] {
        for id in ["long_shadow", "glint"] {
            let mut e = inst(id);
            setf(&mut e, "length", len);
            let o = run(id, &e, &img, &cx());
            assert!(o.px.iter().all(|v| !v.is_nan()), "{id} at {len}");
        }
    }
}

/// A length beyond the picture's extent still sets the weighting: only the work is capped.
#[test]
fn lengths_past_the_picture_keep_their_fade_and_weighting() {
    let mut img = Image::new(16, 16);
    img.px[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let render = |id: &str, len: f64| {
        let mut e = inst(id);
        setf(&mut e, "length", len);
        run(id, &e, &img, &cx())
    };
    let total = |o: &Image| o.px.iter().map(|&v| v as f64).sum::<f64>();
    // 32 is the extent of this 16 x 16 picture
    let (shadow_320, shadow_far) = (total(&render("long_shadow", 320.0)), total(&render("long_shadow", 1e9)));
    assert!(shadow_320 > 0.9 * shadow_far, "fade over the requested 320 px ({shadow_320}) must stay near the unfaded shadow ({shadow_far})");
    assert!(shadow_320 < shadow_far, "the fade still follows the requested length: {shadow_320} vs {shadow_far}");
    let (glint_32, glint_320) = (total(&render("glint", 32.0)), total(&render("glint", 320.0)));
    assert!((glint_32 - glint_320).abs() > 0.01 * glint_32.abs(), "glint weighting follows the requested length: {glint_32} vs {glint_320}");
}

/// Warp Stabilizer in monitors and across sessions: a monitor frame doesn't wait for the
/// analysis (it shows the clip unstabilised and says which analysis it went without), and a
/// finished analysis of a media clip is kept on disk, by what the clip plays rather than where it
/// sits on the timeline.
mod stabilizer_live_and_kept {
    use super::super::temporal::{forget_analysis, key_of, store};
    use super::*;
    use crate::vfx::{stabilizer_analysed, without_waiting_for_analysis};
    use filmcraft_project::TrackMethod;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A clip environment with a media identity.
    struct Identified<'a>(CountingEnv<'a>, Vec<u8>);
    impl FxEnv for Identified<'_> {
        fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
            self.0.frame(dt, upto)
        }
        fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
            self.0.source_frame(dt, scale)
        }
        fn track(&self, i: usize) -> Option<Image> {
            self.0.track(i)
        }
        fn layer_to_output(&self) -> Affine {
            self.0.layer_to_output()
        }
        fn clip_seconds(&self) -> f64 {
            self.0.clip_seconds()
        }
        fn clip_offset(&self) -> f64 {
            self.0.clip_offset()
        }
        fn frame_rate(&self) -> f64 {
            self.0.frame_rate()
        }
        fn media_timecode(&self) -> String {
            String::new()
        }
        fn file_name(&self) -> String {
            String::new()
        }
        fn sequence_name(&self) -> String {
            String::new()
        }
        fn sequence_size(&self) -> (u32, u32) {
            self.0.sequence_size()
        }
        fn source_size(&self) -> (u32, u32) {
            self.0.source_size()
        }
        fn clip_key(&self) -> u64 {
            self.0.clip_key()
        }
        fn analysis_span(&self) -> Option<crate::vfx::AnalysisSpan> {
            Some(crate::vfx::AnalysisSpan { source: self.1.clone(), first: 0 })
        }
    }

    /// One folder for every test here (the folder is a process-wide setting); identities are
    /// unique per test.
    fn cache_dir() -> std::path::PathBuf {
        static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("filmcraft-stabilizer-tests-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            crate::vfx::set_stabilizer_cache_dir(Some(d.clone()));
            d
        })
        .clone()
    }

    fn clip(key: u64, now: f64) -> ClipEnv {
        ClipEnv { w: 96, h: 64, fps: 24.0, secs: 1.0, now, key, seq: (96, 64), pic: shaky }
    }

    fn analyse(env: &dyn FxEnv) -> Option<Arc<crate::vfx::StabilizerPath>> {
        stabilizer_path(env, env.clip_offset(), TrackMethod::Position, false)
    }

    #[test]
    fn a_monitor_frame_does_not_wait_for_the_analysis() {
        let reads = AtomicUsize::new(0);
        let env = CountingEnv(clip(0x11FE_0001, 0.5), &reads, None);
        let e = inst("warp_stabilizer");
        let method = if chv(&e, "method") == 0 { TrackMethod::Position } else { TrackMethod::PositionScaleRotation };
        let key = key_of(&env, method, bv(&e, "detailed"));
        let raw = env.0.render(0.5, 1.0);
        let apply = |img: &mut Image| crate::effects::apply(img, &e, &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
        let (live, waiting) = without_waiting_for_analysis(|| {
            let mut img = raw.clone();
            apply(&mut img);
            img
        });
        assert_eq!(reads.load(Ordering::SeqCst), 0, "no frame read for the monitor frame");
        assert_eq!(live.px, raw.px, "shown unstabilised");
        assert_eq!(waiting, vec![key], "the analysis it went without");
        assert!(!stabilizer_analysed(key));
        // a render outside waits for the analysis, as an export does
        let mut waited = raw.clone();
        apply(&mut waited);
        assert_eq!(reads.load(Ordering::SeqCst), 24);
        assert!(stabilizer_analysed(key));
        assert_ne!(waited.px, raw.px, "stabilised");
        let (again, waiting) = without_waiting_for_analysis(|| {
            let mut img = raw.clone();
            apply(&mut img);
            img
        });
        assert!(waiting.is_empty(), "nothing is missing once it is analysed");
        assert_eq!(again.px, waited.px);
    }

    #[test]
    fn a_finished_analysis_is_read_back_by_the_next_session() {
        cache_dir();
        let id = b"kept by the next session".to_vec();
        let (first, second) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let env = Identified(CountingEnv(clip(0x11FE_0002, 0.0), &first, None), id.clone());
        let made = analyse(&env).unwrap();
        assert_eq!(first.load(Ordering::SeqCst), 24);
        forget_analysis(&env, TrackMethod::Position, false);
        let env = Identified(CountingEnv(clip(0x11FE_0002, 0.0), &second, None), id);
        let read = analyse(&env).unwrap();
        assert_eq!(second.load(Ordering::SeqCst), 0, "read from disk, no frame decoded");
        assert_eq!(read.steps, made.steps);
        assert_eq!((read.w, read.h, read.fps), (made.w, made.h, made.fps));
    }

    #[test]
    fn a_moved_clip_keeps_its_analysis() {
        cache_dir();
        let reads = AtomicUsize::new(0);
        analyse(&Identified(CountingEnv(clip(0x11FE_0003, 0.0), &reads, None), b"moved clip, in 0".to_vec())).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 24);
        // the same media and range at another place on the timeline: another clip key
        analyse(&Identified(CountingEnv(clip(0x11FE_0004, 0.0), &reads, None), b"moved clip, in 0".to_vec())).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 24, "moving the clip keeps its analysis");
        analyse(&Identified(CountingEnv(clip(0x11FE_0004, 0.0), &reads, None), b"moved clip, in 1".to_vec())).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 48, "another source is analysed again");
    }

    #[test]
    fn a_damaged_analysis_file_is_analysed_again() {
        let dir = cache_dir();
        let id = b"damaged on disk".to_vec();
        let reads = AtomicUsize::new(0);
        let env = Identified(CountingEnv(clip(0x11FE_0005, 0.0), &reads, None), id.clone());
        let made = analyse(&env).unwrap();
        let mut full = id.clone();
        full.extend([TrackMethod::Position as u8, 0]);
        let file = dir.join(format!("{:016x}.stab", store::fnv(&full)));
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        forget_analysis(&env, TrackMethod::Position, false);
        let again = analyse(&env).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 48, "a truncated file is ignored");
        assert_eq!(again.steps, made.steps);
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "and replaced by a whole one");
    }

    /// A clip none of whose frames can be read has no analysis to wait for: monitor frames
    /// show it unstabilised instead of asking for its analysis again at every frame.
    #[test]
    fn an_unreadable_clip_is_not_asked_for_again() {
        struct Unreadable(ClipEnv);
        impl FxEnv for Unreadable {
            fn frame(&self, _: f64, _: &EffectInstance) -> Option<Image> {
                None
            }
            fn source_frame(&self, _: f64, _: f32) -> Option<Image> {
                None
            }
            fn track(&self, _: usize) -> Option<Image> {
                None
            }
            fn layer_to_output(&self) -> Affine {
                Affine::IDENTITY
            }
            fn clip_seconds(&self) -> f64 {
                self.0.clip_seconds()
            }
            fn clip_offset(&self) -> f64 {
                self.0.clip_offset()
            }
            fn frame_rate(&self) -> f64 {
                self.0.frame_rate()
            }
            fn media_timecode(&self) -> String {
                String::new()
            }
            fn file_name(&self) -> String {
                String::new()
            }
            fn sequence_name(&self) -> String {
                String::new()
            }
            fn sequence_size(&self) -> (u32, u32) {
                self.0.sequence_size()
            }
            fn source_size(&self) -> (u32, u32) {
                self.0.source_size()
            }
            fn clip_key(&self) -> u64 {
                self.0.clip_key()
            }
        }
        let env = Unreadable(clip(0x11FE_0006, 0.0));
        let key = key_of(&env, TrackMethod::Position, false);
        let (_, waiting) = without_waiting_for_analysis(|| analyse(&env));
        assert_eq!(waiting, vec![key]);
        assert!(analyse(&env).is_none(), "nothing to analyse");
        assert!(stabilizer_analysed(key), "settled: the clip stays unstabilised");
        let (_, waiting) = without_waiting_for_analysis(|| analyse(&env));
        assert!(waiting.is_empty(), "not asked for again");
    }

    /// Two analyses of a source can end close together: the one taken first, written last,
    /// doesn't replace what the other added.
    #[test]
    fn an_older_snapshot_written_late_is_not_kept() {
        use super::super::temporal::ranges::{Range, Ranges};
        use super::super::temporal::save_in_order;
        cache_dir();
        let id = b"saved out of order".to_vec();
        let steps = |n: usize| (0..n).map(|i| Affine::translate(i as f64, 0.0)).collect::<Vec<_>>();
        let older = Ranges { dims: Some((96, 64)), fps: 24.0, ranges: vec![Range { start: 0, steps: steps(10) }] };
        let newer = Ranges { ranges: vec![Range { start: 0, steps: steps(30) }], ..older.clone() };
        save_in_order(0x5A7E_0001, 2, &id, &newer);
        save_in_order(0x5A7E_0001, 1, &id, &older);
        assert_eq!(store::load(&id), Some(newer), "the newer analyses stay");
    }

    #[test]
    fn analysis_files_are_hostile_input() {
        use super::super::temporal::ranges::{Range, Ranges};
        let id = b"clip".to_vec();
        let steps = |n: usize, k: f64| (0..n).map(|i| Affine::translate(i as f64 * 0.25 + k, -0.5)).collect::<Vec<_>>();
        let ranges =
            Ranges { dims: Some((480, 270)), fps: 59.94, ranges: vec![Range { start: -3, steps: steps(20, 0.0) }, Range { start: 40, steps: steps(12, 1.0) }] };
        let bytes = store::encode(&id, &ranges).unwrap();
        assert_eq!(store::decode(&bytes, &id).unwrap(), ranges);
        assert!(store::decode(&bytes, b"another clip").is_none(), "made for another identity");
        for n in 0..bytes.len() {
            assert!(store::decode(&bytes[..n], &id).is_none(), "truncated to {n} bytes");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(store::decode(&longer, &id).is_none(), "trailing bytes");
        for i in 0..bytes.len() {
            for bit in [0x01u8, 0x80] {
                let mut b = bytes.clone();
                b[i] ^= bit;
                if let Some(r) = store::decode(&b, &id) {
                    let (w, h) = r.dims.unwrap();
                    assert!(r.steps() <= 1 << 20 && w > 0 && h > 0 && r.fps > 0.0);
                    assert!(r.ranges.windows(2).all(|p| p[1].start > p[0].last().unwrap()), "ranges in order, sharing no frame");
                    assert!(r.ranges.iter().flat_map(|r| &r.steps).all(|m| [m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite())));
                }
            }
        }
        let nan = Ranges { ranges: vec![Range { start: 0, steps: vec![Affine::translate(f64::NAN, 0.0)] }], ..ranges.clone() };
        assert!(store::decode(&store::encode(&id, &nan).unwrap(), &id).is_none(), "a NaN step");
        let header = |count: u32| {
            [
                b"FCSTAB\x00\x02".as_slice(),
                &4u32.to_le_bytes(),
                b"clip",
                &480u32.to_le_bytes(),
                &270u32.to_le_bytes(),
                &60f64.to_le_bytes(),
                &count.to_le_bytes(),
            ]
            .concat()
        };
        assert!(store::decode(&header(u32::MAX), &id).is_none(), "a range count past the limit allocates nothing");
        let huge = [header(1), i64::MAX.to_le_bytes().to_vec(), u32::MAX.to_le_bytes().to_vec()].concat();
        assert!(store::decode(&huge, &id).is_none(), "a step count past the limit allocates nothing");
        let past = [header(1), (i64::MAX - 1).to_le_bytes().to_vec(), 2u32.to_le_bytes().to_vec(), vec![0; 96]].concat();
        assert!(store::decode(&past, &id).is_none(), "a range past the last frame there is");
        let overlapping = Ranges { ranges: vec![Range { start: 0, steps: steps(4, 0.0) }, Range { start: 4, steps: steps(4, 0.0) }], ..ranges.clone() };
        assert!(store::decode(&store::encode(&id, &overlapping).unwrap(), &id).is_none(), "ranges sharing a frame");
        let old = [b"FCSTAB\x00\x01".as_slice(), &bytes[8..]].concat();
        assert!(store::decode(&old, &id).is_none(), "a file of the first format is analysed again");
    }
}

/// The analysis key of a media clip in a project: what [`without_waiting_for_analysis`] reports
/// for a frame, [`stabilizer_keys`] lists for the project, and moving the clip keeps.
mod stabilizer_keys_of_a_project {
    use super::*;
    use crate::vfx::{AnalysisPhase, AnalysisState, analysis_span, stabilizer_analysed, stabilizer_keys, stabilizer_state, without_waiting_for_analysis};
    use crate::{RenderOptions, SourceMap, render_sequence};
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource, SharedSource};
    use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaIdentity, MediaRef, SequenceSettings, TrackKind};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

    #[test]
    fn a_monitor_frame_reports_the_analysis_the_project_lists() {
        let mut p = Project::new("keys");
        let mut map = SourceMap::default();
        let r = FrameRate::FPS_24;
        let g = GeneratorSource::new(Generator::ColorMatte { color: [0.5, 0.5, 0.5, 1.0] }, 32, 18, r, Tick(10 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let media = p.add_item(
            "matte",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: Some(MediaIdentity { size: 0x5AB1_11E5, fingerprint: 0x5EED_0001 }),
                last_read: None,
            })),
            None,
        );
        map.0.insert(media, Arc::new(g) as SharedSource);
        let seq = p.new_sequence("s", SequenceSettings { width: 32, height: 18, frame_rate: r, ..Default::default() }, 1, 0, None);
        let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(12)), r).unwrap();
        ti.effects.push(inst("warp_stabilizer"));
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);

        let (_, waiting) = without_waiting_for_analysis(|| render_sequence(&p, seq, r.tick_of(3), RenderOptions::default(), &map));
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        let keys = stabilizer_keys(&p);
        assert!(keys.contains(&waiting[0]), "{keys:?} lists {:?}", waiting[0]);
        render_sequence(&p, seq, r.tick_of(3), RenderOptions::default(), &map);
        assert!(stabilizer_analysed(waiting[0]), "a render outside analyses the clip");

        let item = |p: &Project| p.sequence(seq).unwrap().video_tracks[0].items[0].clone();
        let id = |p: &Project| analysis_span(p, p.sequence(seq).unwrap(), &item(p)).unwrap();
        let before = id(&p);
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].start = r.tick_of(40);
        assert_eq!(id(&p), before, "moving the clip keeps its identity");
        assert_eq!(stabilizer_keys(&p), keys);
        let (_, waiting) = without_waiting_for_analysis(|| render_sequence(&p, seq, r.tick_of(43), RenderOptions::default(), &map));
        assert!(waiting.is_empty(), "the moved clip is analysed already");
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].source_in = r.tick_of(2);
        assert_eq!(id(&p).source, before.source, "the same frames of the same source");
        assert_eq!(id(&p).first, before.first + 2, "two frames further in");
        assert_ne!(stabilizer_keys(&p), keys, "another clip key");
    }

    /// Pictures are colour managed into the sequence's working space before they are tracked: the
    /// same clip in sequences managed differently (or with its colour space overridden) is
    /// analysed for each.
    #[test]
    fn colour_management_is_part_of_the_identity() {
        let mut p = Project::new("colour");
        let r = FrameRate::FPS_24;
        let g = GeneratorSource::new(Generator::BarsAndTone, 32, 18, r, Tick(10 * TICKS_PER_SECOND));
        let media = p.add_item(
            "m",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info: g.info().clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: Some(MediaIdentity { size: 0x00C0_100E, fingerprint: 0x00C0_100F }),
                last_read: None,
            })),
            None,
        );
        let mut hlg = SequenceSettings { width: 32, height: 18, frame_rate: r, ..Default::default() };
        hlg.color.working = filmcraft_color::WorkingSpace::Rec2100Hlg;
        let mut wide = SequenceSettings { width: 32, height: 18, frame_rate: r, ..Default::default() };
        wide.color.wide_gamut = !wide.color.wide_gamut;
        let seqs: Vec<ItemId> = [SequenceSettings { width: 32, height: 18, frame_rate: r, ..Default::default() }, hlg, wide]
            .into_iter()
            .map(|st| {
                let seq = p.new_sequence("s", st, 1, 0, None);
                let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(12)), r).unwrap();
                ti.effects.push(inst("warp_stabilizer"));
                p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
                seq
            })
            .collect();
        let span = |p: &Project, seq: ItemId| {
            let q = p.sequence(seq).unwrap();
            analysis_span(p, q, &q.video_tracks[0].items[0]).unwrap().source
        };
        let plain = span(&p, seqs[0]);
        assert_ne!(span(&p, seqs[1]), plain, "an HLG working space");
        assert_ne!(span(&p, seqs[2]), plain, "wide gamut compositing");
        if let Some(ItemKind::Media(m)) = p.items.get_mut(&media).map(|i| &mut i.kind) {
            m.interpret.color_space = Some(filmcraft_color::ColorSpace::Rec2100Hlg);
        }
        assert_ne!(span(&p, seqs[0]), plain, "the clip's colour space overridden");
    }

    /// A generator whose `stop_at`-th frame read stops there: it sets `stop` (when given), or
    /// waits at `gate` twice (when given) so the test can look at the running analysis.
    struct Held {
        inner: GeneratorSource,
        reads: std::sync::atomic::AtomicUsize,
        stop_at: usize,
        stop: Option<Arc<std::sync::atomic::AtomicBool>>,
        gate: Option<Arc<std::sync::Barrier>>,
    }

    impl MediaSource for Held {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            self.inner.info()
        }
        fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            if self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.stop_at {
                if let Some(stop) = &self.stop {
                    stop.store(true, std::sync::atomic::Ordering::SeqCst);
                    // long enough for the request to see it and stop the analysis
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if let Some(gate) = &self.gate {
                    gate.wait();
                    gate.wait();
                }
            }
            self.inner.video_frame(req)
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.inner.audio(start, frames, sample_rate)
        }
    }

    /// A project with one stabilized clip of a moving pattern, read through a [`Held`].
    fn held_project(fingerprint: u64, held: impl FnOnce(GeneratorSource) -> Held) -> (Project, ItemId, SourceMap) {
        let mut p = Project::new("state");
        let mut map = SourceMap::default();
        let r = FrameRate::FPS_24;
        let g = GeneratorSource::new(Generator::BarsAndTone, 32, 18, r, Tick(10 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let media = p.add_item(
            "bars",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: Some(MediaIdentity { size: 0x57A7_E000, fingerprint }),
                last_read: None,
            })),
            None,
        );
        map.0.insert(media, Arc::new(held(g)) as SharedSource);
        let seq = p.new_sequence("s", SequenceSettings { width: 32, height: 18, frame_rate: r, ..Default::default() }, 1, 0, None);
        let mut ti = p.make_track_item(media, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, r.tick_of(48)), r).unwrap();
        ti.effects.push(inst("warp_stabilizer"));
        p.sequence_mut(seq).unwrap().video_tracks[0].items.push(ti);
        (p, seq, map)
    }

    fn state(p: &Project, seq: ItemId) -> AnalysisState {
        let q = p.sequence(seq).unwrap();
        let item = &q.video_tracks[0].items[0];
        let e = item.effects.iter().find(|e| e.effect == "warp_stabilizer").unwrap();
        stabilizer_state(p, q, item, e)
    }

    /// `sequence.inspect` tells agents whether a clip is analysed, being analysed or waiting.
    #[test]
    fn the_state_of_an_analysis_is_reported() {
        let gate = Arc::new(std::sync::Barrier::new(2));
        let g2 = gate.clone();
        let (p, seq, map) = held_project(0x57A7_E001, move |inner| Held { inner, reads: Default::default(), stop_at: 10, stop: None, gate: Some(g2) });
        assert_eq!(state(&p, seq), AnalysisState { phase: AnalysisPhase::Waiting, analyzed: 0, total: 48, position: None }, "nothing has asked for it yet");
        let p = Arc::new(p);
        let map = Arc::new(map);
        let (p2, map2) = (p.clone(), map.clone());
        let render = std::thread::spawn(move || drop(render_sequence(&p2, seq, Tick::ZERO, RenderOptions::default(), &*map2)));
        gate.wait();
        let running = state(&p, seq);
        gate.wait();
        render.join().unwrap();
        assert!(running.phase == AnalysisPhase::Running && (1..48).contains(&running.analyzed) && running.total == 48, "{running:?}");
        assert_eq!(state(&p, seq), AnalysisState { phase: AnalysisPhase::Done, analyzed: 48, total: 48, position: None });
    }

    #[test]
    fn a_stopped_analysis_reports_how_far_it_got() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        let (p, seq, map) = held_project(0x57A7_E002, move |inner| Held { inner, reads: Default::default(), stop_at: 20, stop: Some(s2), gate: None });
        filmcraft_media::cancel::with_cancel(&stop, || drop(render_sequence(&p, seq, Tick::ZERO, RenderOptions::default(), &map)));
        let st = state(&p, seq);
        assert!(st.phase == AnalysisPhase::Waiting && (1..48).contains(&st.analyzed) && st.total == 48, "{st:?}");
    }
}

/// Clips of one source read the same way share its analysis: a trimmed or cut clip reads its
/// path from what was analysed, an extended one analyses only its new frames, and either path is
/// the one a fresh analysis of that clip makes.
mod stabilizer_shared_by_clips_of_a_source {
    use super::super::temporal::{path_of, steps_in_size};
    use super::*;
    use crate::vfx::{AnalysisPhase, stabilizer_state, without_waiting_for_analysis};
    use crate::{RenderOptions, SourceMap, render_sequence};
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{FrameRequest, Generator, MediaInfo, MediaSource, SharedSource};
    use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaIdentity, MediaRef, SequenceSettings, TrackItem, TrackKind};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const R: FrameRate = FrameRate::FPS_24;
    const W: u32 = 96;
    const H: u32 = 64;

    /// 20 s of a texture that jumps a few pixels at every 24 fps frame; counts its reads.
    struct Shaky {
        info: MediaInfo,
        reads: Arc<AtomicUsize>,
        /// The size frames decode to (the picture is the same at any size).
        size: (u32, u32),
    }

    impl MediaSource for Shaky {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let t = R.frame_at(req.time) as f64 / 24.0;
            let (w, h) = self.size;
            let mut px = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let (sx, sy) = (x as f64 * W as f64 / w as f64, y as f64 * H as f64 / h as f64);
                    let v = (shaky(sx, sy, t)[0].clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
                    px.extend([v, v, v, 255]);
                }
            }
            Ok(Arc::new(filmcraft_frame::VideoFrame::rgba8(w, h, px)))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            GeneratorSource::new(Generator::BlackVideo, W, H, R, Tick(TICKS_PER_SECOND)).audio(start, frames, sample_rate)
        }
    }

    struct Fixture {
        p: Project,
        seq: ItemId,
        media: ItemId,
        map: SourceMap,
        reads: Arc<AtomicUsize>,
    }

    /// An empty sequence and the shaky source, with file identity `fingerprint`.
    fn fixture(fingerprint: u64) -> Fixture {
        let mut p = Project::new("shared");
        let mut map = SourceMap::default();
        let g = GeneratorSource::new(Generator::BlackVideo, W, H, R, Tick(20 * TICKS_PER_SECOND));
        let info = g.info().clone();
        let media = p.add_item(
            "shaky",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(g.generator.clone()),
                info: info.clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: Some(MediaIdentity { size: 0x5A4E_D000, fingerprint }),
                last_read: None,
            })),
            None,
        );
        let reads = Arc::new(AtomicUsize::new(0));
        map.0.insert(media, Arc::new(Shaky { info, reads: reads.clone(), size: (W, H) }) as SharedSource);
        let seq = p.new_sequence("s", SequenceSettings { width: W, height: H, frame_rate: R, ..Default::default() }, 1, 0, None);
        Fixture { p, seq, media, map, reads }
    }

    impl Fixture {
        /// Make V1 the stabilized clips `(start, source in, duration)`, in frames.
        fn clips(&mut self, clips: &[(i64, i64, i64)]) {
            let items: Vec<TrackItem> = clips
                .iter()
                .map(|&(start, src_in, dur)| {
                    let mut ti =
                        self.p.make_track_item(self.media, TrackKind::Video, R.tick_of(start), TimeRange::new(R.tick_of(src_in), R.tick_of(dur)), R).unwrap();
                    ti.effects.push(inst("warp_stabilizer"));
                    ti
                })
                .collect();
            self.p.sequence_mut(self.seq).unwrap().video_tracks[0].items = items;
        }
        fn item(&self, i: usize) -> TrackItem {
            self.p.sequence(self.seq).unwrap().video_tracks[0].items[i].clone()
        }
        fn edit(&mut self, i: usize, f: impl FnOnce(&mut TrackItem)) {
            f(&mut self.p.sequence_mut(self.seq).unwrap().video_tracks[0].items[i]);
        }
        fn stabilizer(item: &TrackItem) -> &EffectInstance {
            item.effects.iter().find(|e| e.effect == "warp_stabilizer").unwrap()
        }
        /// The analyses a monitor frame of clip `i` goes without.
        fn missing(&self, i: usize) -> Vec<u64> {
            let t = self.item(i).start + R.tick_of(2);
            without_waiting_for_analysis(|| render_sequence(&self.p, self.seq, t, RenderOptions::default(), &self.map)).1
        }
        /// Render a frame of clip `i` as an export does (waiting for its analysis); the frames
        /// the source read.
        fn render(&self, i: usize) -> usize {
            let before = self.reads.load(Ordering::SeqCst);
            render_sequence(&self.p, self.seq, self.item(i).start + R.tick_of(2), RenderOptions::default(), &self.map);
            self.reads.load(Ordering::SeqCst) - before
        }
        fn path(&self, i: usize) -> Arc<crate::vfx::StabilizerPath> {
            let item = self.item(i);
            path_of(&self.p, self.p.sequence(self.seq).unwrap(), &item, Self::stabilizer(&item)).expect("analysed")
        }
        fn state(&self, i: usize) -> crate::vfx::AnalysisState {
            let item = self.item(i);
            stabilizer_state(&self.p, self.p.sequence(self.seq).unwrap(), &item, Self::stabilizer(&item))
        }
    }

    /// The path a fresh analysis makes of clip `(source in, duration)`: the same frames under
    /// another file identity, so nothing analysed before is used.
    fn fresh(fingerprint: u64, src_in: i64, dur: i64) -> Arc<crate::vfx::StabilizerPath> {
        let mut f = fixture(fingerprint);
        f.clips(&[(0, src_in, dur)]);
        assert!(f.render(0) >= dur as usize, "analysed from scratch");
        f.path(0)
    }

    #[test]
    fn a_shortened_or_cut_clip_reads_its_path_from_what_was_analysed() {
        let mut f = fixture(0x5A4E_0001);
        f.clips(&[(0, 24, 96)]);
        assert!(f.render(0) >= 96);
        assert_eq!(f.path(0).steps.len(), 95);

        // out point 6 frames earlier
        f.edit(0, |c| c.duration = R.tick_of(90));
        assert!(f.missing(0).is_empty(), "nothing to analyse");
        assert_eq!(f.path(0).steps, fresh(0x5A4E_0101, 24, 90).steps);
        // in point 6 frames later
        f.edit(0, |c| {
            c.source_in = R.tick_of(30);
            c.duration = R.tick_of(84);
        });
        assert!(f.missing(0).is_empty(), "nothing to analyse");
        assert_eq!(f.path(0).steps, fresh(0x5A4E_0102, 30, 84).steps);
        assert_eq!(f.state(0).phase, AnalysisPhase::Done);

        // cut in two
        f.clips(&[(0, 24, 40), (40, 64, 56)]);
        assert!(f.missing(0).is_empty() && f.missing(1).is_empty(), "neither half is analysed again");
        assert_eq!(f.path(0).steps, fresh(0x5A4E_0103, 24, 40).steps);
        assert_eq!(f.path(1).steps, fresh(0x5A4E_0104, 64, 56).steps);
    }

    #[test]
    fn an_extended_clip_analyses_only_its_new_frames() {
        let mut f = fixture(0x5A4E_0002);
        f.clips(&[(0, 24, 48)]);
        assert!(f.render(0) >= 48);

        // 12 frames more at the end: the 12, and the last one analysed to join them on
        f.edit(0, |c| c.duration = R.tick_of(60));
        assert_eq!(f.missing(0).len(), 1);
        let st = f.state(0);
        assert_eq!((st.phase, st.analyzed, st.total), (AnalysisPhase::Waiting, 48, 60), "48 of its 60 frames are analysed");
        let reads = f.render(0);
        assert!((13..=16).contains(&reads), "{reads} frames read (13 for the analysis, the rest for the frame shown)");
        assert_eq!(f.path(0).steps, fresh(0x5A4E_0201, 24, 60).steps);

        // 12 frames more at the start
        f.edit(0, |c| {
            c.source_in = R.tick_of(12);
            c.duration = R.tick_of(72);
        });
        let reads = f.render(0);
        assert!((13..=16).contains(&reads), "{reads} frames read");
        assert_eq!(f.path(0).steps, fresh(0x5A4E_0202, 12, 72).steps);
    }

    /// An analysis the application has lined up reports its place in line; a queue withdrawn by
    /// another owner stays.
    #[test]
    fn a_lined_up_analysis_reports_its_place() {
        use crate::vfx::{clear_analysis_queue, set_analysis_queue};
        let mut f = fixture(0x5A4E_0005);
        f.clips(&[(0, 24, 12), (20, 60, 12)]);
        let key =
            |f: &Fixture, i: usize| super::super::temporal::key_of_effect(&f.p, f.p.sequence(f.seq).unwrap(), &f.item(i), Fixture::stabilizer(&f.item(i)));
        let (a, b) = (key(&f, 0), key(&f, 1));
        assert_eq!(f.state(1).phase, AnalysisPhase::Waiting);
        set_analysis_queue(0x0E1, vec![a, b]);
        let st = f.state(1);
        assert_eq!((st.phase, st.position), (AnalysisPhase::Queued, Some(2)));
        clear_analysis_queue(0x0E2);
        assert_eq!(f.state(1).position, Some(2), "another owner's withdrawal leaves it");
        clear_analysis_queue(0x0E1);
        assert_eq!(f.state(1).phase, AnalysisPhase::Waiting);
        // a place among those still to run: a done one ahead of it doesn't count
        f.render(0);
        set_analysis_queue(0x0E1, vec![a, b]);
        assert_eq!(f.state(1).position, Some(1));
        clear_analysis_queue(0x0E1);
    }

    #[test]
    fn steps_change_size_with_the_frames() {
        let m = Affine::translate(2.0, 1.0).then_apply(&Affine::rotate_deg(3.0));
        let got = steps_in_size(vec![m], (100, 50), (200, 100))[0];
        let want = Affine::translate(4.0, 2.0).then_apply(&Affine::rotate_deg(3.0));
        for (g, w) in [got.a, got.b, got.c, got.d, got.e, got.f].iter().zip([want.a, want.b, want.c, want.d, want.e, want.f]) {
            assert!((g - w).abs() < 1e-12, "{got:?} vs {want:?}");
        }
        assert_eq!(steps_in_size(vec![m], (100, 50), (100, 50)), vec![m]);
    }

    /// A proxy and its original can decode to frames of different sizes. What was analysed at one
    /// size stays, and frames read at the other add to it.
    #[test]
    fn frames_of_another_size_add_to_what_was_analysed() {
        let mut f = fixture(0x5A4E_0004);
        f.clips(&[(0, 24, 48), (100, 200, 24)]);
        f.render(0);
        f.render(1);
        let before = f.path(0);
        // the same frames, now decoded half as large again
        let info = f.map.0.get(&f.media).unwrap().info().clone();
        f.map.0.insert(f.media, Arc::new(Shaky { info, reads: f.reads.clone(), size: (W * 3 / 2, H * 3 / 2) }) as SharedSource);
        f.edit(0, |c| c.duration = R.tick_of(60));
        let reads = f.render(0);
        assert!((13..=16).contains(&reads), "{reads} frames read: only the new ones");
        assert_eq!(f.state(0).phase, AnalysisPhase::Done);
        let after = f.path(0);
        assert_eq!((after.w, after.h), (before.w, before.h), "kept at the size analysed first");
        assert_eq!(after.steps[..47], before.steps[..], "what was analysed stays");
        assert!(f.missing(1).is_empty(), "and so does the other clip's analysis");
    }

    #[test]
    fn clips_that_read_other_frames_do_not_share() {
        let mut f = fixture(0x5A4E_0003);
        f.clips(&[(0, 24, 48)]);
        f.render(0);
        let half = Tick(R.frame_duration().0 / 2);
        let cases: [(&str, Box<dyn Fn(&mut TrackItem)>); 4] = [
            ("half a frame in", Box::new(move |c: &mut TrackItem| c.source_in = R.tick_of(24) + half)),
            ("another speed", Box::new(|c: &mut TrackItem| c.speed = 2.0)),
            ("a frame hold", Box::new(|c: &mut TrackItem| c.frame_hold = Some(R.tick_of(30)))),
            ("reversed", Box::new(|c: &mut TrackItem| c.reverse = true)),
        ];
        for (name, edit) in cases {
            f.clips(&[(0, 24, 40)]);
            f.edit(0, |c| edit(c));
            assert_eq!(f.missing(0).len(), 1, "{name}: analysed for itself");
        }
    }
}

/// A stabilised clip covered by opaque clips above it for all its time is listed as hidden
/// (analysed last); anything that might let it show leaves it listed as seen.
mod hidden_stabilizers {
    use super::*;
    use crate::vfx::stabilizer_clips;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{
        ItemId, ItemKind, Keyframe, Label, MediaClip, MediaRef, Param, ParamValue, SequenceSettings, TrackItem, TrackKind, Transition, TransitionId,
    };
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

    const R: FrameRate = FrameRate::FPS_24;

    struct Scene {
        p: Project,
        seq: ItemId,
        cover: ItemId,
    }

    fn media(p: &mut Project, file: bool, alpha: bool) -> ItemId {
        let g = GeneratorSource::new(Generator::BarsAndTone, 64, 36, R, Tick(60 * TICKS_PER_SECOND));
        let mut info = g.info().clone();
        if let Some(v) = &mut info.video {
            v.has_alpha = alpha;
        }
        let media = if file { MediaRef::File { path: "/footage/cover.mov".into() } } else { MediaRef::Generator(g.generator.clone()) };
        p.add_item(
            "m",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media,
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
        )
    }

    /// A stabilised clip on V1 (frames 24..72) and, on V2, cover clips at `(start, duration)`.
    fn scene(covers: &[(i64, i64)]) -> Scene {
        let mut p = Project::new("hidden");
        let shaky = media(&mut p, false, false);
        let cover = media(&mut p, true, false);
        let seq = p.new_sequence("s", SequenceSettings { width: 64, height: 36, frame_rate: R, ..Default::default() }, 2, 0, None);
        let mut s = p.make_track_item(shaky, TrackKind::Video, R.tick_of(24), TimeRange::new(Tick::ZERO, R.tick_of(48)), R).unwrap();
        s.effects.push(inst("warp_stabilizer"));
        let cs: Vec<TrackItem> = covers
            .iter()
            .map(|&(start, dur)| p.make_track_item(cover, TrackKind::Video, R.tick_of(start), TimeRange::new(R.tick_of(start), R.tick_of(dur)), R).unwrap())
            .collect();
        let q = p.sequence_mut(seq).unwrap();
        q.video_tracks[0].items.push(s);
        q.video_tracks[1].items = cs;
        Scene { p, seq, cover }
    }

    impl Scene {
        fn hidden(&self) -> bool {
            stabilizer_clips(&self.p, None)[0].hidden
        }
        fn cover(&mut self, f: impl FnOnce(&mut TrackItem)) {
            f(&mut self.p.sequence_mut(self.seq).unwrap().video_tracks[1].items[0]);
        }
        fn set(&mut self, effect: &str, param: &str, v: ParamValue) {
            self.cover(|c| {
                let e = c.effects.iter_mut().find(|e| e.effect == effect).unwrap();
                e.params.insert(param.into(), Param::new(v));
            });
        }
    }

    #[test]
    fn covered_for_all_its_time() {
        assert!(scene(&[(0, 100)]).hidden(), "one clip over all of it");
        assert!(scene(&[(10, 30), (40, 40)]).hidden(), "two, one after the other");
        assert!(!scene(&[(0, 60)]).hidden(), "the last frames show");
        assert!(!scene(&[(0, 30), (31, 60)]).hidden(), "a frame between them shows");
        assert!(!scene(&[]).hidden());
    }

    #[test]
    fn only_an_opaque_frame_filling_clip_covers() {
        let mut cases: Vec<(&str, Box<dyn Fn(&mut Scene)>)> = vec![
            ("half opacity", Box::new(|s: &mut Scene| s.set("opacity", "opacity", ParamValue::Float(50.0)))),
            ("Multiply", Box::new(|s: &mut Scene| s.set("opacity", "blend", ParamValue::Choice(3)))),
            ("scaled down", Box::new(|s: &mut Scene| s.set("motion", "scale", ParamValue::Float(80.0)))),
            ("moved", Box::new(|s: &mut Scene| s.set("motion", "position", ParamValue::Vec2(filmcraft_geom::Vec2::new(40.0, 18.0))))),
            ("rotated", Box::new(|s: &mut Scene| s.set("motion", "rotation", ParamValue::Float(5.0)))),
            ("another effect", Box::new(|s: &mut Scene| s.cover(|c| c.effects.push(inst("gaussian_blur"))))),
            ("disabled", Box::new(|s: &mut Scene| s.cover(|c| c.enabled = false))),
            ("track off", Box::new(|s: &mut Scene| s.p.sequence_mut(s.seq).unwrap().video_tracks[1].enabled = false)),
            (
                "opacity keyframed",
                Box::new(|s: &mut Scene| {
                    s.cover(|c| {
                        let e = c.effects.iter_mut().find(|e| e.effect == "opacity").unwrap();
                        let mut p = Param::new(ParamValue::Float(100.0));
                        p.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(100.0)), Keyframe::new(R.tick_of(10), ParamValue::Float(0.0))];
                        e.params.insert("opacity".into(), p);
                    })
                }),
            ),
            (
                "media with alpha",
                Box::new(|s: &mut Scene| {
                    if let Some(ItemKind::Media(m)) = s.p.items.get_mut(&s.cover).map(|i| &mut i.kind)
                        && let Some(v) = &mut m.info.video
                    {
                        v.has_alpha = true;
                    }
                }),
            ),
            (
                "a transition",
                Box::new(|s: &mut Scene| {
                    let t = &mut s.p.sequence_mut(s.seq).unwrap().video_tracks[1];
                    let id = t.items[0].id;
                    t.transitions.push(Transition {
                        id: TransitionId(1),
                        effect: inst("cross_dissolve"),
                        start: R.tick_of(30),
                        duration: R.tick_of(10),
                        from: None,
                        to: Some(id),
                        align: Default::default(),
                        reverse: false,
                    });
                }),
            ),
        ];
        assert!(scene(&[(0, 100)]).hidden());
        for (name, f) in cases.drain(..) {
            let mut s = scene(&[(0, 100)]);
            f(&mut s);
            assert!(!s.hidden(), "{name}: the clip under it may show");
        }
        // a generator (a transparent video) never covers
        let mut s = scene(&[(0, 100)]);
        if let Some(ItemKind::Media(m)) = s.p.items.get_mut(&s.cover).map(|i| &mut i.kind) {
            m.media = MediaRef::Generator(Generator::BlackVideo);
        }
        assert!(!s.hidden(), "a generator");
        // larger than the frame still fills it
        let mut s = scene(&[(0, 100)]);
        s.set("motion", "scale", ParamValue::Float(150.0));
        assert!(s.hidden(), "scaled up");
    }

    #[test]
    fn a_clip_on_a_track_turned_off_is_hidden() {
        let mut s = scene(&[]);
        s.p.sequence_mut(s.seq).unwrap().video_tracks[0].enabled = false;
        assert!(s.hidden());
    }
}
