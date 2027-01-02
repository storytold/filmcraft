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

/// #6370: New Light Leaks cover both sides in different colours, with a darker centre.
/// Speed zero freezes the wash, and saved instances keep their earlier defaults.
#[test]
fn light_leaks_washes_and_saved_defaults() {
    let black = solid(320, 180, [0.0; 3]);
    let mut effect = inst("light_leaks");
    let start = run("light_leaks", &effect, &black, &cx());
    let left = start.get(40, 90);
    let right = start.get(280, 90);
    let centre = start.get(160, 90);
    assert!(left[0] > left[1] && right[2] > right[0], "left {left:?}, right {right:?}");
    assert!(centre[0] < left[0] && centre[2] < right[2], "centre {centre:?}");

    let later = FxCtx { seconds: 1.5, ..cx() };
    assert!(max_diff(&start, &run("light_leaks", &effect, &black, &later)) > 0.01);
    setf(&mut effect, "speed", 0.0);
    assert_eq!(max_diff(&start, &run("light_leaks", &effect, &black, &later)), 0.0);

    let mut saved = inst("light_leaks");
    saved.params.remove(filmcraft_project::effect::REFERENCE_LIGHT_LEAKS);
    set(&mut saved, "c1", ParamValue::Color([1.0, 0.45, 0.1, 1.0]));
    set(&mut saved, "c2", ParamValue::Color([1.0, 0.15, 0.35, 1.0]));
    setf(&mut saved, "intensity", 70.0);
    setf(&mut saved, "direction", 30.0);
    let original = run("light_leaks", &saved, &black, &later);
    for id in ["c1", "c2", "intensity", "direction"] {
        saved.params.remove(id);
    }
    assert_eq!(max_diff(&original, &run("light_leaks", &saved, &black, &later)), 0.0);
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

/// Mosaic fills a block with the average of its pixels' sRGB-encoded colours, so a thin line away
/// from the block's centre still tints it; Sharp Colors takes the centre colour instead (#6264).
#[test]
fn mosaic_averages_blocks_unless_sharp_colors() {
    let (bg, line) = ([0.0, 0.05, 0.5, 1.0], [0.9, 0.3, 0.02, 1.0]);
    let mut img = Image::filled(20, 10, bg);
    for y in 0..10 {
        img.px[(y * 20 + 1) * 4..(y * 20 + 2) * 4].copy_from_slice(&line);
    }
    // two 10 × 10 blocks; the line is in the left one, far from its centre
    let encoded: Vec<[f32; 3]> = (0..100).map(|i| enc(Image::unpremul(img.get(i % 10, i / 10)))).collect();
    let mean = dec([0, 1, 2].map(|k| encoded.iter().map(|c| c[k]).sum::<f32>() / 100.0));
    for id in ["mosaic", "mosaic_legacy"] {
        let mut e = inst(id);
        setf(&mut e, "horizontal", 2.0);
        setf(&mut e, "vertical", 1.0);
        let o = run(id, &e, &img, &cx());
        for (x, y) in [(0, 0), (1, 5), (9, 9)] {
            let p = o.get(x, y);
            for k in 0..3 {
                assert!(p[k] > bg[k].min(line[k]) && p[k] < bg[k].max(line[k]), "{id}: ({x}, {y}) {p:?} not between the colours");
                assert!(close(p[k], mean[k], 1e-4), "{id}: ({x}, {y}) {p:?} is not the block mean {mean:?}");
            }
        }
        assert!(o.get(15, 5).iter().zip(bg).all(|(a, b)| close(*a, b, 1e-5)), "{id}: the block without the line keeps its colour");

        set(&mut e, "sharp", ParamValue::Bool(true));
        let o = run(id, &e, &img, &cx());
        assert!(o.get(1, 5).iter().zip(bg).all(|(a, b)| close(*a, b, 1e-5)), "{id}: Sharp Colors takes the centre colour");
    }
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

/// Corner Pin hit testing follows the rendered alpha at pixel centers, including degenerate pins.
#[test]
fn corner_pin_source_matches_rendered_coverage() {
    let corners = ["upper_left", "upper_right", "lower_right", "lower_left"];
    for (name, (w, h), quad) in [
        ("inside", (40, 30), [(4.0, 3.0), (28.0, 5.0), (32.0, 23.0), (6.0, 25.0)]),
        ("outside", (40, 30), [(-8.0, -6.0), (48.0, -6.0), (48.0, 36.0), (-8.0, 36.0)]),
        ("identity", (40, 30), [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)]),
        ("collapsed", (40, 30), [(7.0, 9.0); 4]),
        ("collinear", (40, 30), [(2.0, 9.0), (6.0, 9.0), (14.0, 9.0), (29.0, 9.0)]),
        // The first output pixel samples a quarter pixel beyond the left edge.
        ("fractional translation", (640, 30), [(0.75, 0.0), (640.75, 0.0), (640.75, 30.0), (0.75, 30.0)]),
    ] {
        let pins = quad.map(|(x, y)| Vec2::new(x, y));
        let mut effect = inst("corner_pin");
        for (corner, pin) in corners.into_iter().zip(pins) {
            set(&mut effect, corner, ParamValue::Vec2(pin));
        }
        let mut drawn = picture(w as usize, h as usize);
        distort::corner_pin(&mut drawn, &effect, &cx());
        for y in -1..=h as i32 {
            for x in -1..=w as i32 {
                let at = Vec2::new(f64::from(x) + 0.5, f64::from(y) + 0.5);
                let hit = corner_pin_source(pins, (w, h), at);
                assert_eq!(hit.is_some(), drawn.get_or_clear(x as isize, y as isize)[3] > 0.0, "{name} at {at:?}");
            }
        }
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

/// #6331: on a new 3D Rotate a positive Y Rotation makes the right edge recede (shorter than the
/// left) and a positive X Rotation the top edge (narrower than the bottom), as the reference does,
/// on every frame of an animated rotation; an instance saved without the `reference_sign` flag
/// keeps the opposite tilt.
#[test]
fn rotate_3d_tilts_like_the_reference_on_new_instances_only() {
    let img = solid(64, 48, [1.0, 1.0, 1.0]);
    let col = |o: &Image, x: usize| (0..o.h).map(|y| o.get(x, y)[3]).sum::<f32>();
    let row = |o: &Image, y: usize| (0..o.w).map(|x| o.get(x, y)[3]).sum::<f32>();
    for axis in ["rot_y", "rot_x"] {
        // the rotation keyframed from 0° to 30° over one second
        let mut new = inst("rotate_3d");
        new.params.get_mut(axis).unwrap().keyframes =
            vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), ParamValue::Float(30.0))];
        let mut saved = new.clone();
        saved.params.remove("reference_sign");
        // (the edge the reference sends away, the opposite edge): right and left, or top and bottom
        let edges = |o: &Image| if axis == "rot_y" { (col(o, 53), col(o, 10)) } else { (row(o, 8), row(o, 39)) };
        for s in [0.5, 1.0] {
            let c = FxCtx { t: Tick::from_seconds_f64(s), seconds: s, ..cx() };
            let (away, other) = edges(&run("rotate_3d", &new, &img, &c));
            assert!(away < other, "{axis} at {s} s, new: {away} vs {other}");
            let (away, other) = edges(&run("rotate_3d", &saved, &img, &c));
            assert!(away > other, "{axis} at {s} s, saved: {away} vs {other}");
        }
    }
}

/// A saved Lens Distortion: no `reference_sign` flag and none of the Fill fields.
fn saved_lens(curvature: f64) -> EffectInstance {
    let mut e = inst("lens_distortion");
    setf(&mut e, "curvature", curvature);
    for k in ["reference_sign", "fill_alpha", "fill_color"] {
        e.params.remove(k);
    }
    e
}

/// A picture whose red is x/w and green y/h (linear, opaque): what a pixel of the result holds says
/// where it was sampled from.
fn ramp(w: usize, h: usize) -> Image {
    let mut img = Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.px[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[x as f32 / w as f32, y as f32 / h as f32, 0.0, 1.0]);
        }
    }
    img
}

/// The source point (in pixels) the output pixel `(x, y)` of a Lens Distortion on `ramp` came from.
fn lens_source(e: &EffectInstance, x: usize, y: usize) -> (f32, f32) {
    let (w, h) = (1920, 1080);
    let o = run("lens_distortion", e, &ramp(w, h), &cx());
    let p = o.get(x, y);
    assert!(p[3] > 0.99 && p[2] == 0.0, "({x}, {y}) is not covered: {p:?}");
    (p[0] * w as f32, p[1] * h as f32)
}

/// #6510: on a new Lens Distortion a positive Curvature is barrel: the picture shrinks, the corners
/// are uncovered and Fill Color (white) takes their place, Fill Alpha off leaves them transparent.
/// A negative Curvature is pincushion and keeps the corner covered.
#[test]
fn lens_distortion_new_instance_fills_the_uncovered_corners() {
    let img = solid(64, 48, [1.0, 0.0, 0.0]);
    let mut new = inst("lens_distortion");
    setf(&mut new, "curvature", 50.0);
    let n = run("lens_distortion", &new, &img, &cx());
    let c = n.get(1, 1);
    assert!(c[3] > 0.99 && c[0] > 0.9 && c[1] > 0.9 && c[2] > 0.9, "uncovered corner takes the white fill: {c:?}");
    assert!(n.get(32, 24)[0] > 0.9 && n.get(32, 24)[1] < 0.1, "the middle still shows the picture");
    set(&mut new, "fill_color", ParamValue::Color([0.0, 0.0, 1.0, 1.0]));
    let c = run("lens_distortion", &new, &img, &cx()).get(1, 1);
    assert!(c[2] > 0.9 && c[0] < 0.1, "Fill Color is used: {c:?}");
    set(&mut new, "fill_alpha", ParamValue::Bool(false));
    assert!(run("lens_distortion", &new, &img, &cx()).get(1, 1)[3] < 0.1, "Fill Alpha off: transparent");
    setf(&mut new, "curvature", -50.0);
    set(&mut new, "fill_alpha", ParamValue::Bool(true));
    let c = run("lens_distortion", &new, &img, &cx()).get(1, 1);
    assert!(c[0] > 0.9 && c[2] < 0.1, "pincushion keeps the corner covered by the picture: {c:?}");
}

/// #6510: an instance saved before the change has no flag and no Fill fields; it keeps its bend, its
/// strength and its transparent corners, to the last bit.
#[test]
fn lens_distortion_saved_instance_is_unchanged() {
    let img = picture(64, 48);
    for curvature in [50.0, -50.0] {
        let mut saved = saved_lens(curvature);
        setf(&mut saved, "v_decentering", 10.0);
        let o = run("lens_distortion", &saved, &img, &cx());
        // the warp this effect had before #6510
        let k = curvature / 100.0;
        let (cxp, cyp) = (32.0 + 0.0 / 100.0 * 32.0, 24.0 + 10.0 / 100.0 * 24.0);
        let norm = 32.0f64.hypot(24.0);
        let mut expect = Image::new(64, 48);
        for y in 0..48 {
            for x in 0..64 {
                let (dx, dy) = ((x as f64 + 0.5 - cxp) / norm, (y as f64 + 0.5 - cyp) / norm);
                let s = 1.0 - k * (dx * dx + dy * dy);
                let p = img.sample_bilinear((cxp + dx * s * norm) as f32, (cyp + dy * s * norm) as f32);
                expect.px[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4].copy_from_slice(&p);
            }
        }
        assert_eq!(o.px, expect.px, "curvature {curvature}");
    }
    let o = run("lens_distortion", &saved_lens(-50.0), &solid(64, 48, [1.0, 0.0, 0.0]), &cx());
    assert!(o.get(1, 1)[3] < 0.1, "a saved instance keeps transparent corners");
}

/// #6510: the strength matches the reference on a 1920x1080 frame: at Curvature +50 the grid line
/// of source x 120 is at output x 311 and the one of 720 at 742 (row 545); at -50 the lines of 720
/// and 600 are at 686 and 506. A saved instance of the same value is nowhere near.
#[test]
fn lens_distortion_strength_matches_the_reference() {
    let mut e = inst("lens_distortion");
    setf(&mut e, "curvature", 50.0);
    for (x, src) in [(311, 120.0), (742, 720.0)] {
        let (sx, _) = lens_source(&e, x, 545);
        assert!((sx - src).abs() < 4.0, "+50: output {x} came from {sx}, the reference has {src}");
    }
    setf(&mut e, "curvature", -50.0);
    for (x, src) in [(686, 720.0), (506, 600.0)] {
        let (sx, _) = lens_source(&e, x, 545);
        assert!((sx - src).abs() < 4.0, "-50: output {x} came from {sx}, the reference has {src}");
    }
    let mut saved = saved_lens(50.0);
    saved.params.insert("curvature".into(), Param::new(ParamValue::Float(50.0)));
    let (sx, _) = lens_source(&saved, 311, 545);
    assert!((sx - 120.0).abs() > 40.0, "a saved instance keeps its own strength: {sx}");
}

/// #6510: the reference's Vertical Decentering moves the picture along x and its Horizontal
/// Decentering along y, at every Curvature (checked at 0, 50 and 100): at 50 a positive value pulls the
/// source of a point left of the centre further on (right, down), a negative one back, the centre stays,
/// and a point above the centre moves far less than one to its left.
#[test]
fn lens_distortion_decentering_moves_the_picture_like_the_reference() {
    for curvature in [0.0, 50.0, 100.0] {
        let mut e = inst("lens_distortion");
        setf(&mut e, "curvature", curvature);
        let base = lens_source(&e, 480, 540);
        let above = lens_source(&e, 960, 300);
        for (id, sign) in [("v_decentering", 50.0), ("v_decentering", -50.0), ("h_decentering", 50.0), ("h_decentering", -50.0)] {
            setf(&mut e, id, sign);
            let axis = |p: (f32, f32)| if id == "v_decentering" { (p.0, p.1) } else { (p.1, p.0) };
            // along the decentred axis (first) and across it (second)
            let (m, o) = axis(lens_source(&e, 480, 540));
            let (m0, o0) = axis(base);
            assert!((m - m0) as f64 * sign.signum() > 100.0, "{id} {sign} at {curvature}: moved by {}", m - m0);
            assert!((o - o0).abs() < 20.0, "{id} {sign} at {curvature}: the other axis moved by {}", o - o0);
            // 240 px above the centre the term is y² only: far less than what 480 px left of it gives (3x²),
            // and not the 3y² the tangential model of lens calibration would have
            let (m, _) = axis(lens_source(&e, 960, 300));
            let (m0, _) = axis(above);
            let (up, left) = ((m - m0) as f64 * sign.signum(), (axis(lens_source(&e, 480, 540)).0 - axis(base).0) as f64 * sign.signum());
            assert!(up > 7.0 && up < 25.0 && up < left * 0.2, "{id} {sign} at {curvature}: above {up}, left {left}");
            let (cx_, cy_) = lens_source(&e, 960, 540);
            assert!((cx_ - 960.0).abs() < 3.0 && (cy_ - 540.0).abs() < 3.0, "the centre stays: {cx_}, {cy_}");
            setf(&mut e, id, 0.0);
        }
    }
}

/// #6510: like the reference, a strong pincushion folds back: at Curvature -100 the grid line of source
/// x 840 is at output x 823, and the lines of source x 720 are at both 606 and 212.
#[test]
fn lens_distortion_strong_pincushion_folds_like_the_reference() {
    let mut e = inst("lens_distortion");
    setf(&mut e, "curvature", -100.0);
    for (x, src) in [(823, 840.0), (606, 720.0), (212, 720.0)] {
        let (sx, _) = lens_source(&e, x, 545);
        assert!((sx - src).abs() < 4.0, "-100: output {x} came from {sx}, the reference has {src}");
    }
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

/// New Lens Flares start at (0.3, 0.3) of the frame (#6370); a saved instance whose centre is
/// still unresolved keeps rendering at the frame centre.
#[test]
fn unresolved_lens_flare_centre_keeps_the_frame_centre() {
    let (w, h) = (40usize, 24usize);
    let base = Image::filled(w, h, [0.0, 0.0, 0.0, 1.0]);
    let at = |x: f64, y: f64| {
        let mut e = inst("lens_flare");
        set(&mut e, "center", ParamValue::Vec2(Vec2::new(x, y)));
        run("lens_flare", &e, &base, &cx())
    };
    let unresolved = run("lens_flare", &inst("lens_flare"), &base, &cx());
    assert!(max_diff(&unresolved, &at(w as f64 / 2.0, h as f64 / 2.0)) < 1e-5, "unresolved centre renders at the frame centre");
    assert!(max_diff(&unresolved, &at(0.3 * w as f64, 0.3 * h as f64)) > 0.01, "and not at the new default");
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
fn fill_preserves_coverage_across_disconnected_shapes_and_keyframes() {
    // Two blue pixels with different coverage, separated by a transparent hole.
    let mut img = Image::new(3, 1);
    img.px.copy_from_slice(&[0., 0., 1., 1., 0., 0., 0., 0., 0., 0., 0.25, 0.25]);
    let mut e = inst("fill");
    set(&mut e, "color", ParamValue::Color([1., 0., 0., 1.]));
    let opacity = |time, value| Keyframe::new(Tick(time), ParamValue::Float(value));
    e.params.get_mut("opacity").unwrap().keyframes = vec![opacity(0, 0.), opacity(10, 100.)];
    let saved: EffectInstance = serde_json::from_slice(&serde_json::to_vec(&e).unwrap()).unwrap();
    let at = |time| run("fill", &saved, &img, &FxCtx { t: Tick(time), ..cx() });
    assert_eq!(at(0).px, img.px);
    let mid = at(5);
    assert!((mid.px[0] - 0.5).abs() < 1e-6 && (mid.px[2] - 0.5).abs() < 1e-6);
    assert_eq!(mid.px[11], img.px[11]);
    assert_eq!(&at(10).px[..], &[1., 0., 0., 1., 0., 0., 0., 0., 0.25, 0., 0., 0.25]);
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
fn vr_gradient_count_preserves_saved_points_and_ignores_hidden_ones() {
    let id = "vr_color_gradients";
    let img = picture(96, 48);
    let draw = |e: &EffectInstance| run(id, e, &img, &cx());
    let mut e = inst(id);
    let baseline = draw(&e);
    assert_eq!(e.param("point_count").unwrap().value, ParamValue::Choice(2));
    let mut old = e.clone();
    old.params.retain(|key, _| {
        matches!(
            key.as_str(),
            "frame_layout" | "blend" | "mode" | "opacity" | "c1" | "c2" | "c3" | "p1_lon" | "p1_lat" | "p2_lon" | "p2_lat" | "p3_lon" | "p3_lat"
        )
    });
    assert_eq!(draw(&old).px, baseline.px);
    set(&mut e, "point_count", ParamValue::Choice(0));
    set(&mut e, "c1", ParamValue::Color([1., 0., 0., 1.]));
    assert!(draw(&e).px.as_chunks::<4>().0.iter().all(|p| *p == [1., 0., 0., 1.]));
    set(&mut e, "point_count", ParamValue::Choice(7));
    let eight = draw(&e);
    setf(&mut e, "p8_lon", -42.);
    setf(&mut e, "p8_lat", 29.);
    assert!(max_diff(&draw(&e), &eight) > 0.01);
    set(&mut e, "point_count", ParamValue::Choice(6));
    let seven = draw(&e);
    set(&mut e, "c8", ParamValue::Color([0., 1., 0., 1.]));
    assert_eq!(draw(&e).px, seven.px);
    let mut saved: EffectInstance = serde_json::from_slice(&serde_json::to_vec(&e).unwrap()).unwrap();
    set(&mut saved, "point_count", ParamValue::Choice(7));
    assert!(max_diff(&draw(&saved), &seven) > 0.01);
    assert_eq!(saved.param("p8_lon").unwrap().value, ParamValue::Float(-42.));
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

/// #6340: a new VR Projection moves the picture left for a positive Pan, as the reference does, on
/// every frame of an animated Pan; an instance saved without the `reference_sign` flag keeps
/// moving it right, and so does VR Rotate Sphere.
#[test]
fn vr_projection_pan_turns_like_the_reference_on_new_instances_only() {
    // a bright column on black, away from the wrap so a quarter turn either way stays inside
    let mut img = solid(64, 32, [0.0, 0.0, 0.0]);
    for y in 0..32 {
        for x in 23..26 {
            img.px[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
    }
    let centre = |o: &Image| {
        let (sum, mass) = (0..64).map(|x| (x as f32 * o.get(x, 16)[0], o.get(x, 16)[0])).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        sum / mass
    };
    let before = centre(&img);
    // Pan keyframed from 0° to 90° over one second
    let animate = |e: &mut EffectInstance| {
        let p = e.params.get_mut("pan").unwrap();
        p.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(0.0)), Keyframe::new(Tick::from_seconds_f64(1.0), ParamValue::Float(90.0))];
    };
    let mut new = inst("vr_projection");
    animate(&mut new);
    let mut saved = new.clone();
    saved.params.remove("reference_sign");
    let mut sphere = inst("vr_rotate_sphere");
    animate(&mut sphere);
    for s in [0.5, 1.0] {
        let c = FxCtx { t: Tick::from_seconds_f64(s), seconds: s, ..cx() };
        let (new, saved, sphere) = (centre(&run("vr", &new, &img, &c)), centre(&run("vr", &saved, &img, &c)), centre(&run("vr", &sphere, &img, &c)));
        assert!(new < before && before < saved, "at {s} s: new {new}, before {before}, saved {saved}");
        assert!(sphere > before, "at {s} s: sphere {sphere}, before {before}");
    }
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
    /// The picture is the media: two envs with one key but different pictures are two projects.
    fn source_key(&self) -> u64 {
        self.pic as usize as u64
    }
    /// The media is as long as the clip.
    fn media_frame(&self, at: f64, scale: f32) -> Option<Image> {
        Some(self.render((at * self.secs * self.fps).round() / self.fps, scale))
    }
}

/// A [`ClipEnv`] that counts the frames read from it. With `late`, frames past the first quarter
/// of the clip come from `late` (given the scale) instead: none when the preview cancels or the
/// bytes are loading, or one of another size.
struct Interrupted<'a> {
    clip: ClipEnv,
    late: Option<&'a (dyn Fn(f32) -> Option<Image> + Sync)>,
    reads: std::sync::atomic::AtomicUsize,
    /// shows no media of its own, as a nested sequence
    nested: bool,
}
impl Interrupted<'_> {
    fn read(&self, at: f64, scale: f32, frame: impl FnOnce() -> Option<Image>) -> Option<Image> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match self.late {
            Some(late) if at > 0.25 => late(scale),
            _ => frame(),
        }
    }
}
impl FxEnv for Interrupted<'_> {
    fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
        self.clip.frame(dt, upto)
    }
    fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
        self.read((self.clip.now + dt) / self.clip.secs, scale, || self.clip.source_frame(dt, scale))
    }
    fn media_frame(&self, at: f64, scale: f32) -> Option<Image> {
        self.read(at, scale, || self.clip.media_frame(at, scale))
    }
    fn track(&self, index: usize) -> Option<Image> {
        self.clip.track(index)
    }
    fn layer_to_output(&self) -> Affine {
        self.clip.layer_to_output()
    }
    fn clip_seconds(&self) -> f64 {
        self.clip.clip_seconds()
    }
    fn clip_offset(&self) -> f64 {
        self.clip.clip_offset()
    }
    fn frame_rate(&self) -> f64 {
        self.clip.frame_rate()
    }
    fn media_timecode(&self) -> String {
        self.clip.media_timecode()
    }
    fn file_name(&self) -> String {
        self.clip.file_name()
    }
    fn sequence_name(&self) -> String {
        self.clip.sequence_name()
    }
    fn sequence_size(&self) -> (u32, u32) {
        self.clip.sequence_size()
    }
    fn source_size(&self) -> (u32, u32) {
        self.clip.source_size()
    }
    fn clip_key(&self) -> u64 {
        self.clip.clip_key()
    }
    fn source_key(&self) -> u64 {
        if self.nested { 0 } else { self.clip.source_key() }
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

/// The stabilizer analysis cache is process-global; these tests clear and fill it, so they must not
/// run at the same time or one test's `clear` would empty another test's cache mid-render.
fn stabilizer_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn warp_stabilizer_removes_camera_jitter() {
    let _guard = stabilizer_test_lock();
    let (w, h) = (192, 128);
    let mk = |now: f64| ClipEnv { w, h, fps: 24.0, secs: 1.0, now, key: 0xC0FFEE, seq: (w as u32, h as u32), pic: shaky };
    let mut e = inst("warp_stabilizer");
    set(&mut e, "result", ParamValue::Choice(1)); // No Motion
    set(&mut e, "framing", ParamValue::Choice(0)); // Stabilize Only
    set(&mut e, "stabilize", ParamValue::Bool(true));
    clear_stabilizer_cache();
    // the Stabilize button analyses the clip; rendering then reads the cache
    let env0 = mk(0.0);
    let method = filmcraft_project::TrackMethod::PositionScaleRotation;
    let path = stabilizer_path(&env0, 0.0, method, false).unwrap();
    e.analysis = Some(path.to_analysis(env0.clip_key(), method, false));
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
    // rendering alone never analyses: the project's analysis is all it reads
    assert!(cached_stabilizer_path(&env, method, false).is_some());
}

#[test]
fn warp_stabilizer_only_reads_the_analysis_stored_in_the_effect() {
    let _guard = stabilizer_test_lock();
    let (w, h) = (96, 64);
    let mk = |now: f64| ClipEnv { w, h, fps: 24.0, secs: 1.0, now, key: 0x5A17_AB1E, seq: (w as u32, h as u32), pic: shaky };
    let method = filmcraft_project::TrackMethod::PositionScaleRotation;
    clear_stabilizer_cache();
    // the flag is on but nothing was analysed: the picture is unchanged and no analysis starts
    let mut e = inst("warp_stabilizer");
    set(&mut e, "stabilize", ParamValue::Bool(true));
    let env = mk(0.2);
    let raw = env.render(0.2, 1.0);
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.2, env: Some(&env), ..cx() });
    assert_eq!(img.px, raw.px, "rendering must not analyse or warp without an analysis");
    assert!(cached_stabilizer_path(&env, method, false).is_none());
    // an analysis in memory is not enough: an undone Stabilize leaves it behind but the effect has
    // none, so the picture stays as it is
    let path = stabilizer_path(&env, 0.0, method, false).unwrap();
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.2, env: Some(&env), ..cx() });
    assert_eq!(img.px, raw.px, "the process-wide cache must not stabilise an effect without an analysis");
    // the effect's own analysis stabilises
    e.analysis = Some(path.to_analysis(env.clip_key(), method, false));
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.2, env: Some(&env), ..cx() });
    assert_ne!(img.px, raw.px, "a stored analysis is applied");
    // without the Stabilize flag the effect leaves the picture alone, even with the analysis
    set(&mut e, "stabilize", ParamValue::Bool(false));
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.2, env: Some(&env), ..cx() });
    assert_eq!(img.px, raw.px);
}

/// A new analysis replaces the cached one for the same clip key: the footage under a clip can be
/// replaced without changing the key, and Stabilize must look at the new picture.
#[test]
fn stabilizing_again_analyses_the_clip_again_instead_of_reusing_the_cache() {
    fn calm(x: f64, y: f64, _t: f64) -> [f32; 3] {
        texture(x, y)
    }
    let _guard = stabilizer_test_lock();
    let (w, h) = (96, 64);
    let method = filmcraft_project::TrackMethod::PositionScaleRotation;
    let old = ClipEnv { w, h, fps: 24.0, secs: 1.0, now: 0.0, key: 0xFEED, seq: (w as u32, h as u32), pic: shaky };
    let new = ClipEnv { pic: calm, ..ClipEnv { w, h, fps: 24.0, secs: 1.0, now: 0.0, key: 0xFEED, seq: (w as u32, h as u32), pic: shaky } };
    clear_stabilizer_cache();
    let first = stabilizer_path(&old, 0.0, method, false).unwrap();
    let second = stabilizer_path(&new, 0.0, method, false).unwrap();
    let motion = |p: &StabilizerPath| p.steps.iter().map(|a| a.e.abs() + a.f.abs()).sum::<f64>();
    assert!(motion(&first) > motion(&second) * 2.0, "the second analysis saw the new picture ({} vs {})", motion(&first), motion(&second));
}

/// A stored analysis is untrusted (project files, imported timelines): one that is too long,
/// holds absurd motion, or was taken at another frame rate must be ignored, not applied or hang.
#[test]
fn warp_stabilizer_ignores_hostile_stored_analyses() {
    let _guard = stabilizer_test_lock();
    let (w, h) = (96, 64);
    let mk = |now: f64| ClipEnv { w, h, fps: 24.0, secs: 1.0, now, key: 0xBAD5, seq: (w as u32, h as u32), pic: shaky };
    let method = filmcraft_project::TrackMethod::PositionScaleRotation;
    let env = mk(0.2);
    clear_stabilizer_cache();
    let good = stabilizer_path(&env, 0.0, method, false).unwrap().to_analysis(env.clip_key(), method, false);
    let mut e = inst("warp_stabilizer");
    set(&mut e, "stabilize", ParamValue::Bool(true));
    let raw = env.render(0.2, 1.0);
    let renders = |a: &filmcraft_project::effect::StabilizerAnalysis| {
        let mut e = e.clone();
        e.analysis = Some(a.clone());
        let mut img = raw.clone();
        crate::effects::apply(&mut img, &e, &FxCtx { seconds: 0.2, env: Some(&env), ..cx() });
        img.px != raw.px
    };
    assert!(renders(&good), "the untouched analysis is used");
    let n = good.steps.len();
    let pack = |steps: Vec<[f32; 4]>| filmcraft_project::effect::pack_steps(&steps);
    let unpacked = filmcraft_project::effect::unpack_steps(&good.steps).unwrap();
    assert_eq!(unpacked.len() + 1, 24, "a second at 24 fps is 24 frames");
    let mut oversized = good.clone();
    oversized.steps = pack(vec![[0.0; 4]; 30_000]);
    assert!(!renders(&oversized), "more steps than the analysis cap");
    let mut wrong_length = good.clone();
    wrong_length.steps = pack(vec![[0.0; 4]; n / 4]);
    assert!(!renders(&wrong_length), "a different frame count than the clip has");
    let mut huge = good.clone();
    let mut v = unpacked.clone();
    v[3][0] = 1.0e9;
    huge.steps = pack(v);
    assert!(!renders(&huge), "a translation of a billion pixels");
    let mut spun = good.clone();
    let mut v = unpacked.clone();
    v[3][3] = 20.0;
    spun.steps = pack(v);
    assert!(!renders(&spun), "a scale of e^20");
    // the same analysis in a sequence at another frame rate: not served from what the first render decoded
    let at_30 = ClipEnv { fps: 30.0, ..mk(0.2) };
    let raw30 = at_30.render(0.2, 1.0);
    let mut e30 = e.clone();
    e30.analysis = Some(good.clone());
    let mut img = raw30.clone();
    crate::effects::apply(&mut img, &e30, &FxCtx { seconds: 0.2, env: Some(&at_30), ..cx() });
    assert_eq!(img.px, raw30.px, "an analysis taken at 24 fps is not used at 30 fps, even after it was used at 24");
    let mut other_rate = good.clone();
    other_rate.fps = 30.0;
    assert!(!renders(&other_rate), "taken at another frame rate than the sequence's");
    let mut long_text = good.clone();
    long_text.steps = "A".repeat(10_000_000);
    assert!(!renders(&long_text), "a step list far longer than any analysis");
}

/// The key of a clip is its source range: moving the clip on the timeline keeps its analysis.
#[test]
fn clip_key_ignores_the_timeline_position_but_not_the_source_range() {
    let item: TrackItem = serde_json::from_value(serde_json::json!({
        "id": 1, "item": 7, "name": "m", "label": "Violet", "start": 0, "duration": Tick::from_seconds_f64(2.0).0, "source_in": 0,
        "speed": 1.0, "enabled": true, "effects": []
    }))
    .expect("track item");
    let mut moved = item.clone();
    moved.start = Tick::from_seconds_f64(30.0);
    assert_eq!(clip_key(&item), clip_key(&moved), "moving a clip keeps its analysis");
    let mut trimmed = item.clone();
    trimmed.source_in = Tick::from_seconds_f64(1.0);
    assert_ne!(clip_key(&item), clip_key(&trimmed), "a different in-point is a different source range");
    let mut slower = item.clone();
    slower.speed = 0.5;
    assert_ne!(clip_key(&item), clip_key(&slower));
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
        assert!(most <= ANALYSIS_BLOCK + 1, "{most} frames alive at once for a block of {ANALYSIS_BLOCK}");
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
}

#[test]
fn warp_stabilizer_uses_the_analysis_saved_in_the_project() {
    let _guard = stabilizer_test_lock();
    let (w, h) = (192, 128);
    let mk = |now: f64, key: u64| ClipEnv { w, h, fps: 24.0, secs: 1.0, now, key, seq: (w as u32, h as u32), pic: shaky };
    let method = filmcraft_project::TrackMethod::PositionScaleRotation;
    let fresh = mk(0.0, 0x5EED);
    clear_stabilizer_cache();
    let path = stabilizer_path(&fresh, 0.0, method, false).unwrap();
    let mut e = inst("warp_stabilizer");
    set(&mut e, "result", ParamValue::Choice(1)); // No Motion
    set(&mut e, "framing", ParamValue::Choice(0)); // Stabilize Only
    set(&mut e, "stabilize", ParamValue::Bool(true));
    e.analysis = Some(path.to_analysis(fresh.clip_key(), method, false));
    // a reopened project has no in-memory cache: only the analysis saved with the effect remains
    clear_stabilizer_cache();
    assert!(cached_stabilizer_path(&fresh, method, false).is_none());
    let now = 9.0 / 24.0;
    let env = mk(now, fresh.key);
    let raw = env.render(now, 1.0);
    let mut st = raw.clone();
    crate::effects::apply(&mut st, &e, &FxCtx { seconds: now, env: Some(&env), ..cx() });
    assert_ne!(st.px, raw.px, "the saved analysis stabilises the clip after reopening the project");
    // a clip that moved or was trimmed no longer matches the saved analysis and stays untouched
    clear_stabilizer_cache();
    let moved = mk(now, fresh.key + 1);
    let raw = moved.render(now, 1.0);
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: now, env: Some(&moved), ..cx() });
    assert_eq!(img.px, raw.px, "a stored analysis is ignored once the clip key changed");
    // a damaged analysis is ignored rather than applied
    clear_stabilizer_cache();
    if let Some(a) = e.analysis.as_mut() {
        a.steps = "not base64!!".to_string();
    }
    let env = mk(now, fresh.key);
    let raw = env.render(now, 1.0);
    let mut img = raw.clone();
    crate::effects::apply(&mut img, &e, &FxCtx { seconds: now, env: Some(&env), ..cx() });
    assert_eq!(img.px, raw.px, "a damaged saved analysis is ignored");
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

#[test]
fn auto_reframe_keeps_letterbox_bars_out_of_the_frame() {
    // a 2.4:1 picture (rows 12 to 77) letterboxed in 160 x 90, a bright disc right of centre
    fn scope(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if !(12.0..78.0).contains(&y) {
            return [0.0; 3];
        }
        if (x - 110.0).hypot(y - 45.0) < 10.0 { [0.8; 3] } else { [0.3; 3] }
    }
    // for a 9:16 sequence the frame shows the layer's centred 9:16 window, columns 55 to 105
    let env = ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key: 0xBA55, seq: (90, 160), pic: scope };
    let mut img = env.render(0.5, 1.0);
    crate::effects::apply(&mut img, &inst("auto_reframe"), &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    for y in 0..90 {
        for x in 56..104 {
            assert!(img.get(x, y)[0] > 0.2, "black at ({x}, {y})");
        }
    }
}

#[test]
fn crop_black_bars_off_looks_at_no_frames_and_frames_as_before() {
    // the letterboxed scope of `auto_reframe_keeps_letterbox_bars_out_of_the_frame`, its own
    // function so no other test has its bars cached
    fn scope(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if !(12.0..78.0).contains(&y) {
            return [0.0; 3];
        }
        if (x - 110.0).hypot(y - 45.0) < 10.0 { [0.8; 3] } else { [0.3; 3] }
    }
    let run = |key, nested, crop: bool| {
        let env = Interrupted {
            clip: ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key, seq: (90, 160), pic: scope },
            late: None,
            reads: Default::default(),
            nested,
        };
        let mut ar = inst("auto_reframe");
        set(&mut ar, "crop_bars", ParamValue::Bool(crop));
        let mut img = env.clip.render(0.5, 1.0);
        crate::effects::apply(&mut img, &ar, &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
        (img, env.reads.load(std::sync::atomic::Ordering::Relaxed))
    };
    // off first, so nothing is cached for this media; a clip without media of its own never looks
    // for bars, as on main
    let ((off, off_reads), (plain, plain_reads)) = (run(0xC0B1, false, false), run(0xC0B2, true, false));
    assert_eq!(off_reads, plain_reads, "off, the effect read frames to look for bars");
    assert!(max_diff(&off, &plain) < 1e-6, "off, the frame isn't the one without bar cropping");
    let (on, on_reads) = run(0xC0B3, false, true);
    assert!(on_reads > off_reads, "on, the effect looks for bars");
    assert!(max_diff(&on, &off) > 0.1, "on, the bars are cropped");
}

#[test]
fn an_old_auto_reframe_crops_black_bars_and_one_saved_off_stays_off() {
    fn scope(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if !(12.0..78.0).contains(&y) {
            return [0.0; 3];
        }
        if (x - 110.0).hypot(y - 45.0) < 10.0 { [0.8; 3] } else { [0.3; 3] }
    }
    // through the project file's form of the effect
    let reload = |e: &EffectInstance| serde_json::from_str::<EffectInstance>(&serde_json::to_string(e).unwrap()).unwrap();
    let black_rows = |e: &EffectInstance| {
        let env = ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key: 0xC0B4, seq: (90, 160), pic: scope };
        let mut img = env.render(0.5, 1.0);
        crate::effects::apply(&mut img, e, &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
        (0..90).filter(|&y| (56..104).all(|x| img.get(x, y)[0] < 0.1)).count()
    };
    // saved before the checkbox existed: on
    let mut old = inst("auto_reframe");
    old.params.remove("crop_bars");
    let old = reload(&old);
    assert!(old.param("crop_bars").is_none());
    assert_eq!(find_effect("auto_reframe").and_then(|d| d.param("crop_bars")).map(|p| p.default.clone()), Some(ParamValue::Bool(true)));
    assert_eq!(black_rows(&old), 0, "an old Auto Reframe shows the bars");
    // saved off: reopens off, and the bars show
    let mut off = inst("auto_reframe");
    set(&mut off, "crop_bars", ParamValue::Bool(false));
    let off = reload(&off);
    assert_eq!(off.param("crop_bars").map(|p| p.value.clone()), Some(ParamValue::Bool(false)));
    assert!(black_rows(&off) > 10, "off, the bars stay");
}

#[test]
fn the_active_picture_is_inside_bars_on_both_sides_only() {
    fn pillarbox(x: f64, _y: f64, _t: f64) -> [f32; 3] {
        if (40.0..120.0).contains(&x) { [0.3; 3] } else { [0.0; 3] }
    }
    fn dark_top(_x: f64, y: f64, _t: f64) -> [f32; 3] {
        if y < 30.0 { [0.0; 3] } else { [0.3; 3] }
    }
    fn black(_x: f64, _y: f64, _t: f64) -> [f32; 3] {
        [0.0; 3]
    }
    let active = |key, pic| temporal::active_picture(&ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.0, key, seq: (90, 160), pic });
    // 4:3 in 16:9: columns 40 to 119, and one more on each side
    assert_eq!(active(0xBA56, pillarbox), [41.0 / 160.0, 0.0, 1.0 - 41.0 / 160.0, 1.0]);
    // black on one side only (a night sky) and a black clip have no bars
    assert_eq!(active(0xBA57, dark_top), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(active(0xBA58, black), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn clips_with_one_key_but_other_media_get_their_own_active_picture() {
    // two projects can give their clips the same ids and timing, so the same clip key
    fn scope(_x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (12.0..78.0).contains(&y) { [0.3; 3] } else { [0.0; 3] }
    }
    fn full(_x: f64, _y: f64, _t: f64) -> [f32; 3] {
        [0.3; 3]
    }
    let active = |pic| temporal::active_picture(&ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBA59, seq: (90, 160), pic });
    assert_eq!(active(scope), [0.0, 13.0 / 90.0, 1.0, 1.0 - 13.0 / 90.0]);
    assert_eq!(active(full), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn bars_seen_in_part_of_the_clip_are_not_kept() {
    // the clip opens on a dark shot lit across the middle, then shows a full picture
    fn dark_open(_x: f64, y: f64, t: f64) -> [f32; 3] {
        if t < 0.25 && !(30.0..60.0).contains(&y) { [0.0; 3] } else { [0.3; 3] }
    }
    let clip = || ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBA5A, seq: (90, 160), pic: dark_open };
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel = |_| {
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        None
    };
    let cancelled = Interrupted { clip: clip(), late: Some(&cancel), reads: Default::default(), nested: false };
    let partial = filmcraft_media::cancel::with_cancel(&stop, || temporal::active_picture(&cancelled));
    assert!(partial[1] > 0.0, "the dark shot alone looks letterboxed");
    // on the web, frames whose bytes are still loading don't arrive either
    let loading = |_| {
        filmcraft_media::pending::mark();
        None
    };
    let loading = Interrupted { clip: clip(), late: Some(&loading), reads: Default::default(), nested: false };
    temporal::active_picture(&loading);
    filmcraft_media::pending::take();
    // with every frame there, the clip has no bars
    assert_eq!(temporal::active_picture(&clip()), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn frames_of_another_size_count_for_the_bars() {
    // an image sequence whose first frame is letterboxed and the others full pictures, larger
    fn opens_letterboxed(_x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (20.0..70.0).contains(&y) { [0.3; 3] } else { [0.0; 3] }
    }
    let full = |scale: f32| {
        let (w, h) = ((192.0 * scale).round() as usize, (108.0 * scale).round() as usize);
        Some(Image::filled(w, h, [0.3, 0.3, 0.3, 1.0]))
    };
    let env = Interrupted {
        clip: ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBA5D, seq: (90, 160), pic: opens_letterboxed },
        late: Some(&full),
        reads: Default::default(),
        nested: false,
    };
    assert_eq!(temporal::active_picture(&env), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn a_nested_sequence_has_no_bars() {
    // Nothing tells the cache that a nested sequence's content changed, so a letterboxed one
    // would keep its bars after its picture is replaced by a full one: it gets none.
    fn letterboxed(_x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (18.0..72.0).contains(&y) { [0.3; 3] } else { [0.0; 3] }
    }
    let env = Interrupted {
        clip: ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.0, key: 0xBA5E, seq: (90, 160), pic: letterboxed },
        late: None,
        reads: Default::default(),
        nested: true,
    };
    assert_eq!(temporal::active_picture(&env), [0.0, 0.0, 1.0, 1.0]);
}

#[test]
fn moving_or_trimming_a_clip_keeps_its_bars() {
    fn scope(_x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (15.0..75.0).contains(&y) { [0.4; 3] } else { [0.0; 3] }
    }
    let placed = |key, secs, now| Interrupted {
        clip: ClipEnv { w: 160, h: 90, fps: 24.0, secs, now, key, seq: (90, 160), pic: scope },
        late: None,
        reads: Default::default(),
        nested: false,
    };
    let first = placed(0xBA5B, 2.0, 0.5);
    let bars = temporal::active_picture(&first);
    assert!(bars[1] > 0.0 && first.reads.into_inner() > 0);
    // trimmed to half its length and moved: another clip key, length and time in the clip
    let trimmed = placed(0xBA5C, 1.0, 0.25);
    assert_eq!(temporal::active_picture(&trimmed), bars);
    assert_eq!(trimmed.reads.into_inner(), 0, "looked at the media again");
}

/// Auto Reframe with a mask over the whole of a 160 x 90 layer (the mask itself is applied by the
/// compositor; here it only marks the effect as masked).
fn masked_reframe() -> EffectInstance {
    let mut ar = inst("auto_reframe");
    ar.masks.push(filmcraft_project::Mask::new("m", filmcraft_project::MaskPath::rect(0.0, 0.0, 160.0, 90.0)));
    ar
}

/// The 160 x 90 layer of `pic`, 1:1 in a 90 x 160 frame, after `ar`.
fn reframed_in_band(pic: fn(f64, f64, f64) -> [f32; 3], key: u64, ar: &EffectInstance) -> Image {
    let env = ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key, seq: (90, 160), pic };
    let mut img = env.render(0.5, 1.0);
    crate::effects::apply(&mut img, ar, &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    img
}

/// Pixels brighter than 0.5.
fn bright(img: &Image) -> usize {
    (0..img.h).flat_map(|y| (0..img.w).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 0.5).count()
}

#[test]
fn a_masked_auto_reframe_zooms_inside_a_layer_smaller_than_the_frame() {
    // The cover skips a masked Auto Reframe on the sequence's aspect, so the effect zooms inside
    // the layer, to the frame's height: 160 / 90. An unmasked one whose cover is declined (the
    // frame's centre off the picture) keeps Reframe Zoom's own 100 %.
    fn disc(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (x - 110.0).hypot(y - 45.0) < 10.0 { [0.8; 3] } else { [0.2; 3] }
    }
    let width = |img: &Image| (0..160).filter(|&x| img.get(x, 45)[0] > 0.5).count();
    let masked = width(&reframed_in_band(disc, 0xBEF1, &masked_reframe()));
    assert!(masked > 30, "the disc, 20 px wide, is {masked} px wide");
    let unmasked = width(&reframed_in_band(disc, 0xBEF2, &inst("auto_reframe")));
    assert!((19..=21).contains(&unmasked), "unmasked, the disc is {unmasked} px wide");
}

#[test]
fn a_masked_auto_reframe_follows_the_subject_up_and_down_too() {
    // near the top of the layer: the window moves up to it, so it stays in view
    fn high(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (x - 80.0).hypot(y - 10.0) < 4.0 { [0.8; 3] } else { [0.2; 3] }
    }
    let img = reframed_in_band(high, 0xBEF3, &masked_reframe());
    assert!(bright(&img) > 0, "the disc left the layer");
}

/// A [`ClipEnv`] placed in the frame by `at` instead of at its top left.
struct Placed {
    clip: ClipEnv,
    at: Affine,
}
impl FxEnv for Placed {
    fn frame(&self, dt: f64, upto: &EffectInstance) -> Option<Image> {
        self.clip.frame(dt, upto)
    }
    fn source_frame(&self, dt: f64, scale: f32) -> Option<Image> {
        self.clip.source_frame(dt, scale)
    }
    fn track(&self, index: usize) -> Option<Image> {
        self.clip.track(index)
    }
    fn layer_to_output(&self) -> Affine {
        self.at
    }
    fn clip_seconds(&self) -> f64 {
        self.clip.clip_seconds()
    }
    fn clip_offset(&self) -> f64 {
        self.clip.clip_offset()
    }
    fn frame_rate(&self) -> f64 {
        self.clip.frame_rate()
    }
    fn media_timecode(&self) -> String {
        self.clip.media_timecode()
    }
    fn file_name(&self) -> String {
        self.clip.file_name()
    }
    fn sequence_name(&self) -> String {
        self.clip.sequence_name()
    }
    fn sequence_size(&self) -> (u32, u32) {
        self.clip.sequence_size()
    }
    fn source_size(&self) -> (u32, u32) {
        self.clip.source_size()
    }
    fn clip_key(&self) -> u64 {
        self.clip.clip_key()
    }
}

#[test]
fn a_masked_auto_reframe_keeps_the_subject_in_the_part_of_the_layer_that_shows() {
    // A 160 x 90 layer moved down a 90 x 160 frame (its point (80, 45) at (45, 179)): only its
    // rows 0 to 26 show, and a subject near its top must stay in them.
    fn high(x: f64, y: f64, _t: f64) -> [f32; 3] {
        if (x - 80.0).hypot(y - 20.0) < 4.0 { [0.8; 3] } else { [0.2; 3] }
    }
    let env =
        Placed { clip: ClipEnv { w: 160, h: 90, fps: 24.0, secs: 1.0, now: 0.5, key: 0xBEF4, seq: (90, 160), pic: high }, at: Affine::translate(-35.0, 134.0) };
    let mut img = env.clip.render(0.5, 1.0);
    crate::effects::apply(&mut img, &masked_reframe(), &FxCtx { seconds: 0.5, env: Some(&env), ..cx() });
    let shown = (0..26).flat_map(|y| (35..125).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 0.5).count();
    assert!(shown > 0, "the disc is out of the rows that show");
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

    #[test]
    fn a_subclip_of_a_subclip_keys_on_its_media() {
        let mut p = Project::new("subclips");
        let mut map = SourceMap::default();
        let media = add(&mut p, &mut map, GeneratorSource::demo(DemoScene::OceanSunset));
        let range = TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND));
        let sub = p.add_item("Sub", Label::Iris, ItemKind::Subclip { parent: media, range, restrict_trims: true }, None);
        let sub_of_sub = p.add_item("Sub of Sub", Label::Iris, ItemKind::Subclip { parent: sub, range, restrict_trims: true }, None);
        let key = crate::vfx::media_key(&p, media);
        assert_ne!(key, 0);
        assert_eq!(crate::vfx::media_key(&p, sub), key);
        assert_eq!(crate::vfx::media_key(&p, sub_of_sub), key);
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

    /// How the 16:9 clip of the Auto Reframe tests sits in a 9:16 sequence.
    #[derive(Clone, Copy)]
    struct Setup {
        reframe: bool,
        aspect: u32,
        masked: bool,
        scale_to_frame: bool,
        scale: f64,
        rotation: f64,
        effects: bool,
    }
    impl Default for Setup {
        fn default() -> Self {
            Setup { reframe: true, aspect: 0, masked: false, scale_to_frame: false, scale: 100.0, rotation: 0.0, effects: true }
        }
    }

    /// A 64 x 36 clip in a 36 x 64 sequence, with Auto Reframe as `s` sets it, at frame 12.
    fn reframed(s: Setup) -> Image {
        let r = FrameRate::FPS_24;
        let mut p = Project::new("reframe");
        let mut map = SourceMap::default();
        let clip = add(&mut p, &mut map, GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 64, 36, r, Tick(10 * TICKS_PER_SECOND)));
        let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
        let mut ar = inst("auto_reframe");
        set(&mut ar, "aspect", ParamValue::Choice(s.aspect));
        if s.masked {
            ar.masks.push(filmcraft_project::Mask::new("m", filmcraft_project::MaskPath::rect(0.0, 0.0, 32.0, 36.0)));
        }
        place(&mut p, seq, 0, clip, if s.reframe { vec![ar] } else { vec![] });
        let ti = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        ti.scale_to_frame = s.scale_to_frame;
        let motion = ti.effect_mut("motion").unwrap();
        motion.params.get_mut("scale").unwrap().value = ParamValue::Float(s.scale);
        motion.params.get_mut("rotation").unwrap().value = ParamValue::Float(s.rotation);
        render_sequence(&p, seq, r.tick_of(12), RenderOptions { effects: s.effects, ..RenderOptions::default() }, &map)
    }

    #[test]
    fn auto_reframe_on_the_sequence_fills_a_frame_of_another_aspect() {
        // A 16:9 clip in a 9:16 sequence, Auto Reframe on the sequence's aspect (its default). At
        // Motion's defaults the clip stayed a band (rows 14 to 49), the zoom kept inside its own
        // picture; after Fill Frame the zoom applied twice.
        let plain = reframed(Setup::default());
        for y in [2, 61] {
            assert!((0..36).all(|x| plain.get(x, y)[3] > 0.99), "row {y} is not covered");
        }
        // Scale to Frame Size, Fill Frame (64 / 36 = 177.8 %) and Fill Frame with the 9:16 aspect
        // chosen by hand show the same window
        let fill = 64.0 / 36.0 * 100.0;
        for (s2f, scale, aspect) in [(true, 100.0, 0), (false, fill, 0), (false, fill, 1)] {
            let d = max_diff(&reframed(Setup { scale_to_frame: s2f, scale, aspect, ..Setup::default() }), &plain);
            assert!(d < 1e-3, "scale to frame {s2f}, scale {scale}, aspect {aspect}: {d}");
        }
    }

    #[test]
    fn layer_matrix_places_a_mask_where_the_render_applies_it() {
        // A mask on an effect after Auto Reframe works on the layer, which the cover then scales
        // into the frame: overlays draw it with `layer_matrix`, and Motion alone puts it elsewhere.
        // Also with Position moved, where the cover scales about the clip's centre.
        let r = FrameRate::FPS_24;
        let frame = |invert: bool, position: Option<Vec2>| {
            let mut p = Project::new("outline");
            let mut map = SourceMap::default();
            let clip = add(&mut p, &mut map, GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 64, 36, r, Tick(10 * TICKS_PER_SECOND)));
            let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
            let mut inv = inst("invert");
            let mut mask = filmcraft_project::Mask::new("m", filmcraft_project::MaskPath::rect(34.0, 14.0, 40.0, 20.0));
            mask.feather = Param::new(ParamValue::Float(0.0));
            inv.masks.push(mask);
            place(&mut p, seq, 0, clip, if invert { vec![inst("auto_reframe"), inv] } else { vec![inst("auto_reframe")] });
            if let Some(at) = position {
                let ti = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
                ti.effect_mut("motion").unwrap().params.get_mut("position").unwrap().value = ParamValue::Vec2(at);
            }
            let img = render_sequence(&p, seq, r.tick_of(12), RenderOptions::default(), &map);
            let s = p.sequence(seq).unwrap();
            let it = &s.video_tracks[0].items[0];
            (img, crate::layer_matrix(&p, s, it, (64, 36), None, it.effect_time_at(r.tick_of(12))))
        };
        for position in [None, Some(Vec2::new(12.0, 32.0))] {
            let ((plain, _), (inverted, m)) = (frame(false, position), frame(true, position));
            let changed: Vec<(usize, usize)> = (0..64)
                .flat_map(|y| (0..36).map(move |x| (x, y)))
                .filter(|&(x, y)| (0..3).any(|c| (plain.get(x, y)[c] - inverted.get(x, y)[c]).abs() > 0.05))
                .collect();
            assert!(!changed.is_empty(), "{position:?}: the masked Invert shows");
            let (x0, x1) = (changed.iter().map(|p| p.0).min().unwrap() as f64, changed.iter().map(|p| p.0).max().unwrap() as f64 + 1.0);
            let (y0, y1) = (changed.iter().map(|p| p.1).min().unwrap() as f64, changed.iter().map(|p| p.1).max().unwrap() as f64 + 1.0);
            let centre = m.apply(Vec2::new(37.0, 17.0));
            assert!(
                (centre.x - (x0 + x1) / 2.0).abs() < 1.0 && (centre.y - (y0 + y1) / 2.0).abs() < 1.0,
                "{position:?}: drawn at {centre:?}, applied over x {x0}..{x1}, y {y0}..{y1}"
            );
        }
    }

    #[test]
    fn an_adjustment_layer_is_placed_by_motion_alone() {
        // An adjustment layer renders inside its Motion frame, with no cover: a click outside
        // that frame is not on it, even with Auto Reframe on the sequence's aspect.
        let r = FrameRate::FPS_24;
        let mut p = Project::new("adjust");
        let a = p.add_item("Adjustment Layer", Label::Lavender, ItemKind::AdjustmentLayer { width: 18, height: 32, rate: r, duration: r.tick_of(48) }, None);
        let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
        place(&mut p, seq, 0, a, vec![inst("auto_reframe")]);
        p.sequence_mut(seq).unwrap().video_tracks[0].items[0].scale_to_frame = false;
        let s = p.sequence(seq).unwrap();
        let m = crate::layer_matrix(&p, s, &s.video_tracks[0].items[0], (18, 32), None, Tick::ZERO);
        let on_layer = |x: f64, y: f64| {
            let q = m.inverse().unwrap().apply(Vec2::new(x, y));
            q.x >= 0.0 && q.y >= 0.0 && q.x <= 18.0 && q.y <= 32.0
        };
        assert!(on_layer(18.0, 32.0), "the frame's centre is on the layer");
        assert!(!on_layer(2.0, 2.0), "a corner of the frame, outside the layer's 9..27 x 16..48, is on it");
    }

    #[test]
    fn auto_reframe_puts_the_subject_where_position_says() {
        // Auto Reframe moves the subject to the clip's centre. With Position 6 px right of the
        // frame's centre, the reframed clip's centre stays 6 px right, as after Fill Frame; the
        // zoom was about the point under the frame's centre, which moved it 6 x 1.78 px.
        let r = FrameRate::FPS_24;
        let mut p = Project::new("reframe");
        let mut map = SourceMap::default();
        let clip = add(&mut p, &mut map, GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 64, 36, r, Tick(10 * TICKS_PER_SECOND)));
        let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: r, ..Default::default() }, 1, 0, None);
        place(&mut p, seq, 0, clip, vec![inst("auto_reframe")]);
        let ti = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        ti.effect_mut("motion").unwrap().params.get_mut("position").unwrap().value = ParamValue::Vec2(Vec2::new(24.0, 32.0));
        let s = p.sequence(seq).unwrap();
        let it = &s.video_tracks[0].items[0];
        let motion = crate::motion_matrix(s, it, (64, 36), None, it.source_in);
        let cover = crate::reframe_cover(s, it, (64, 36), motion);
        let centre = cover.apply(Vec2::new(32.0, 18.0));
        assert!((centre.x - 24.0).abs() < 1e-6 && (centre.y - 32.0).abs() < 1e-6, "the clip's centre is at {centre:?}");
        // and the picture still covers the frame
        let inv = cover.inverse().unwrap();
        for corner in [Vec2::new(0.0, 0.0), Vec2::new(36.0, 0.0), Vec2::new(0.0, 64.0), Vec2::new(36.0, 64.0)] {
            let q = inv.apply(corner);
            assert!((-1e-6..=64.0 + 1e-6).contains(&q.x) && (-1e-6..=36.0 + 1e-6).contains(&q.y), "corner {corner:?} maps to {q:?}");
        }
    }

    #[test]
    fn auto_reframe_zooms_the_layer_only_as_far_as_the_frame_needs() {
        enum Want {
            /// every pixel three in from the frame's edges is picture
            Covered,
            /// the frame Motion alone gives, without Auto Reframe
            AsWithout,
            /// rows 2 and 61 stay off the clip, as at Motion's defaults
            Band,
        }
        let rows = [
            ("a quarter turn covers the frame by itself", Setup { rotation: 90.0, ..Setup::default() }, Want::AsWithout),
            ("at 45 degrees the corners are covered too", Setup { rotation: 45.0, ..Setup::default() }, Want::Covered),
            ("with effects off, Motion's framing stays", Setup { effects: false, ..Setup::default() }, Want::AsWithout),
            ("a masked Auto Reframe doesn't zoom the whole layer", Setup { masked: true, ..Setup::default() }, Want::Band),
        ];
        for (name, setup, want) in rows {
            let img = reframed(setup);
            match want {
                Want::Covered => {
                    let edges = (3..33).flat_map(|x| [(x, 3), (x, 60)]).chain((3..61).flat_map(|y| [(3, y), (32, y)]));
                    for (x, y) in edges {
                        assert!(img.get(x, y)[3] > 0.99, "{name}: ({x}, {y}) is not covered");
                    }
                }
                Want::AsWithout => {
                    let d = max_diff(&img, &reframed(Setup { reframe: false, ..setup }));
                    assert!(d < 1e-4, "{name}: {d}");
                }
                Want::Band => {
                    for y in [2, 61] {
                        assert!((0..36).all(|x| img.get(x, y)[3] < 0.01), "{name}: row {y} is covered");
                    }
                }
            }
        }
    }

    /// A 64 x 36 movie of one picture: a grey band with a light disc, between bars of `bar` (rows
    /// 0 to 4 and 31 to 35).
    struct Letterboxed {
        info: filmcraft_media::MediaInfo,
        frame: Arc<filmcraft_frame::VideoFrame>,
    }

    impl MediaSource for Letterboxed {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Ok(self.frame.clone())
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
        }
    }

    fn letterboxed(name: &str, bar: [u8; 3], bars: bool) -> Letterboxed {
        let (w, h) = (64u32, 36u32);
        let px: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32 - 32.0, (i / w) as f32 - 18.0);
                let [r, g, b] = if bars && !(5.0..31.0).contains(&(y + 18.0)) {
                    bar
                } else if x * x + y * y < 36.0 {
                    [230; 3]
                } else {
                    [120; 3]
                };
                [r, g, b, 255]
            })
            .collect();
        let frame = Arc::new(filmcraft_frame::VideoFrame::rgba8(w, h, px));
        let info = filmcraft_media::MediaInfo {
            name: name.into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: Tick(10 * TICKS_PER_SECOND),
            video: Some(filmcraft_media::VideoStreamInfo {
                width: w,
                height: h,
                frame_rate: FrameRate::FPS_24,
                par: (1, 1),
                codec: "test".into(),
                pixel_format: "RGBA 8-bit".into(),
                color: filmcraft_color::ColorInfo::SRGB_FULL,
                has_alpha: false,
                bitrate: None,
                hdr: None,
                color_assumed: None,
                dolby_vision: None,
                dolby_vision_switches: false,
            }),
            audio_streams: Vec::new(),
            container: "test".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        Letterboxed { info, frame }
    }

    /// `src` as the file `path` of a new item.
    fn add_file(p: &mut Project, map: &mut SourceMap, path: &str, src: Letterboxed) -> ItemId {
        let info = src.info.clone();
        let id = p.add_item(
            path,
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::File { path: path.into() },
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
        map.0.insert(id, Arc::new(src) as SharedSource);
        id
    }

    /// A 36 x 64 sequence (BT.2020 primaries with `wide`) showing `item` with Auto Reframe.
    fn reframing_sequence(p: &mut Project, item: ItemId, wide: bool) -> ItemId {
        let color = filmcraft_color::ColorPipeline { wide_gamut: wide, ..filmcraft_color::ColorPipeline::REC709 };
        let seq = p.new_sequence("s", SequenceSettings { width: 36, height: 64, frame_rate: FrameRate::FPS_24, color, ..Default::default() }, 1, 0, None);
        place(p, seq, 0, item, vec![inst("auto_reframe")]);
        seq
    }

    /// What Auto Reframe finds as the picture of the first clip of `seq`, rendered with `sources`.
    fn bars_seen(p: &Project, seq: ItemId, sources: &SourceMap) -> [f64; 4] {
        let s = p.sequence(seq).unwrap();
        let env = crate::vfx::ItemEnv {
            project: p,
            seq: s,
            item: &s.video_tracks[0].items[0],
            t: FrameRate::FPS_24.tick_of(12),
            opts: RenderOptions::default(),
            sources,
            want: 1.0,
            layer_size: (64, 36),
            layer_to_output: Affine::IDENTITY,
            tc: "",
        };
        temporal::active_picture(&env)
    }

    #[test]
    fn the_bars_of_a_clip_dont_depend_on_which_sequence_shows_it_first() {
        // Dark red edges: over the black threshold in Rec. 709 primaries, under it in BT.2020's.
        // Each sequence alone, then after the other one, in one process.
        let seen = |path: &str, wide_first: bool| {
            let mut p = Project::new("orders");
            let mut map = SourceMap::default();
            let clip = add_file(&mut p, &mut map, path, letterboxed(path, [28, 0, 0], true));
            let (rec709, wide) = (reframing_sequence(&mut p, clip, false), reframing_sequence(&mut p, clip, true));
            let order = if wide_first { [wide, rec709] } else { [rec709, wide] };
            order.map(|seq| bars_seen(&p, seq, &map))
        };
        let [wide_alone, _] = seen("orders-a.mov", true);
        let [_, wide_after] = seen("orders-b.mov", false);
        assert_eq!(wide_after, wide_alone, "the wide-gamut sequence got the Rec. 709 one's bars");
        let [rec709_alone, _] = seen("orders-c.mov", false);
        let [_, rec709_after] = seen("orders-d.mov", true);
        assert_eq!(rec709_after, rec709_alone, "the Rec. 709 sequence got the wide-gamut one's bars");
    }

    #[test]
    fn a_proxy_gets_its_own_bars() {
        // Previews read a proxy while proxies are on, exports the file: one result must not
        // stand for the other. A proxy with bars, then the file without.
        let mut p = Project::new("proxy");
        let mut map = SourceMap::default();
        let clip = add_file(&mut p, &mut map, "proxied.mov", letterboxed("proxied_proxy.mov", [0; 3], true));
        let seq = reframing_sequence(&mut p, clip, false);
        assert!(bars_seen(&p, seq, &map)[1] > 0.0, "the proxy's bars weren't found");
        map.0.insert(clip, Arc::new(letterboxed("proxied.mov", [0; 3], false)) as SharedSource);
        assert_eq!(bars_seen(&p, seq, &map), [0.0, 0.0, 1.0, 1.0], "the file got the proxy's bars");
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

#[test]
fn saved_camera_blur_and_edge_feather_without_the_field_keep_their_old_zero() {
    let img = picture(48, 32);
    for (id, k) in [("camera_blur", "percent"), ("edge_feather", "amount")] {
        let mut saved = inst(id);
        saved.params.remove(k);
        let mut zero = inst(id);
        setf(&mut zero, k, 0.0);
        let fresh = inst(id);
        assert_eq!(run(id, &saved, &img, &cx()), run(id, &zero, &img, &cx()), "{id}: a saved instance without `{k}` renders as 0");
        assert!(max_diff(&run(id, &fresh, &img, &cx()), &img) > 1e-3, "{id}: a new instance changes the picture");
    }
}
