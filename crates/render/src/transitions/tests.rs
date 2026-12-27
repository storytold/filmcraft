//! Property and golden tests for every video transition.
//!
//! Golden fingerprints (`goldens.txt`): a 4×4 grid of mean 8-bit RGB values at p = 0.25 / 0.5 /
//! 0.75 on two procedural test frames. Re-bless after an intended change with
//! `FILMCRAFT_BLESS=1 cargo test -p filmcraft-render transitions::tests::golden_fingerprints`
//! and review the diff.

use filmcraft_geom::Vec2;
use filmcraft_project::{EffectDef, EffectKind, ParamKind, ParamValue, effect_defs};

use super::*;

const W: usize = 128;
const H: usize = 72;

/// Outgoing test frame: warm horizontal ramp with a checker overlay.
fn frame_a() -> Image {
    paint(W, H, |x, y| {
        let u = x / W as f32;
        let cell = W as f32 / 8.0;
        let chk = if ((x / cell).floor() as i32 + (y / cell).floor() as i32) % 2 == 0 { 0.15 } else { 0.0 };
        [0.2 + 0.7 * u + chk, 0.1 + 0.3 * (y / H as f32), 0.05 + chk, 1.0]
    })
}
/// Incoming test frame: cool vertical ramp with a bright disc.
fn frame_b() -> Image {
    paint(W, H, |x, y| {
        let v = y / H as f32;
        let d = ((x - W as f32 * 0.62).powi(2) + (y - H as f32 * 0.4).powi(2)).sqrt();
        let disc = if d < H as f32 * 0.22 { 0.6 } else { 0.0 };
        [0.05 + disc, 0.2 + 0.2 * v + disc, 0.4 + 0.5 * v, 1.0]
    })
}

fn transitions() -> impl Iterator<Item = &'static EffectDef> {
    effect_defs().iter().filter(|d| d.kind == EffectKind::VideoTransition)
}

fn mean_abs(a: &Image, b: &Image) -> f32 {
    a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.px.len() as f32
}

fn timed_flicker(effect: EffectInstance) -> filmcraft_project::Transition {
    filmcraft_project::Transition {
        id: filmcraft_project::TransitionId(1),
        effect,
        start: Tick(137),
        duration: Tick(600),
        from: None,
        to: None,
        align: Default::default(),
        reverse: false,
    }
}

#[test]
fn camera_dissolve_can_move_without_retiming_either_shot() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("motion_camera").unwrap().instance();
    let mut legacy = e.clone();
    legacy.params.remove("dissolve_duration");
    legacy.params.remove("dissolve_position");
    for p in [0.25, 0.4, 0.5, 0.6, 0.75] {
        assert_eq!(apply(&e, &a, &b, p), apply(&legacy, &a, &b, p));
    }

    let at = |e: &EffectInstance, p| apply(e, &a, &b, p);
    let outgoing = at(&legacy, 0.25);
    let incoming = at(&legacy, 0.75);
    e.param_mut("dissolve_position").unwrap().value = ParamValue::Float(25.0);
    assert!(mean_abs(&at(&e, 0.25), &outgoing) > 0.01);
    assert_eq!(at(&e, 0.75), incoming);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
    let cut = at(&e, 0.25);
    assert_ne!(cut, outgoing);
    assert_ne!(cut, b);
    assert_eq!(at(&e, 0.24), at(&legacy, 0.24));
    let early = at(&e, 0.5);
    e.param_mut("dissolve_position").unwrap().value = ParamValue::Float(75.0);
    assert_eq!(at(&e, 0.25), outgoing);
    assert_eq!(at(&e, 0.75), incoming);
    assert!(mean_abs(&early, &at(&e, 0.5)) > 0.01);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    let full = at(&e, 0.25);
    assert!(mean_abs(&full, &outgoing) > 0.01);
    e.param_mut("dissolve_position").unwrap().value = ParamValue::Float(0.0);
    assert_eq!(at(&e, 0.25), full);
    assert_eq!(at(&e, 0.0), a);
    assert_eq!(at(&e, 1.0), b);
}

#[test]
fn flicker_holds_whole_frames_relative_to_the_start() {
    let mut tr = timed_flicker(filmcraft_project::find_effect("flicker").unwrap().instance());
    let frame = Tick(10);
    for frames in [60, 83] {
        tr.duration = Tick(frames * frame.0);
        for hold in [1, 3, 10] {
            tr.effect.param_mut("hold_frames").unwrap().value = ParamValue::Float(hold as f64);
            for i in 0..frames {
                let p = flicker_progress(&tr, tr.start + Tick(i * frame.0), frame);
                assert_eq!(p, (i - i % hold) as f32 / frames as f32);
            }
            assert_eq!(flicker_progress(&tr, tr.start + tr.duration, frame), 1.0);
        }
    }
    tr.effect.params.remove("hold_frames");
    let t = tr.start + Tick(17);
    assert_eq!(flicker_progress(&tr, t, frame), tr.progress(t) as f32);
}

#[test]
fn vhs_desaturation_preserves_old_frames_and_adjusts_only_colour() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("vhs_damage").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("desaturation");
    assert_eq!(e.param("desaturation").unwrap().value, ParamValue::Float(40.0));
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&old, &a, &b, p), apply(&e, &a, &b, p));
    }

    e.param_mut("desaturation").unwrap().value = ParamValue::Float(0.0);
    let colour = apply(&e, &a, &b, 0.5);
    e.param_mut("desaturation").unwrap().value = ParamValue::Float(100.0);
    let muted = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&colour, &muted) > 0.01);
    for (src, dst) in colour.px.as_chunks::<4>().0.iter().zip(muted.px.as_chunks::<4>().0) {
        assert!((luma(*src) - luma(*dst)).abs() < 1e-5);
        assert_eq!(src[3], dst[3]);
    }
    e.param_mut("amount").unwrap().value = ParamValue::Float(100.0);
    let grey = apply(&e, &a, &b, 0.5);
    assert!(grey.px.as_chunks::<4>().0.iter().all(|[r, g, b, _]| (r - g).abs() < 1e-6 && (g - b).abs() < 1e-6));
    e.param_mut("amount").unwrap().value = ParamValue::Float(0.0);
    let clean = apply(&e, &a, &b, 0.5);
    e.param_mut("desaturation").unwrap().value = ParamValue::Float(0.0);
    assert_eq!(clean, apply(&e, &a, &b, 0.5));
}

#[test]
fn flicker_blend_still_works_when_the_hold_spans_the_transition() {
    let a = Image::filled(2, 2, [1.0, 0.0, 0.0, 1.0]);
    let b = Image::filled(2, 2, [0.0, 0.0, 1.0, 1.0]);
    let mut tr = timed_flicker(filmcraft_project::find_effect("flicker").unwrap().instance());
    tr.duration = Tick(100);
    tr.effect.param_mut("hold_frames").unwrap().value = ParamValue::Float(10.0);
    for reverse in [false, true] {
        tr.reverse = reverse;
        let at = |i: i64| apply_timed(&tr, &a, &b, tr.start + Tick(i * 10), Tick(10), 1.0);
        assert_eq!(at(0), a);
        assert_eq!(at(10), b);
        let [red, _, blue, _] = at(5).get(0, 0);
        assert!((red / (red + blue) - 0.6).abs() < 1e-5);
    }
}
#[test]
fn earthquake_can_blend_without_moving_either_shot() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("earthquake").unwrap().instance();
    e.params.get_mut("strength").unwrap().value = ParamValue::Float(0.0);
    // Even with Shake and Motion Blur enabled, matching features must stay put.
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&e, &a, &a, p), a);
    }
    assert_eq!(apply(&e, &a, &b, 0.25), a);
    let middle = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&middle, &a) > 0.01 && mean_abs(&middle, &b) > 0.01);

    e.params.get_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    let early = apply(&e, &a, &b, 0.25);
    assert!(mean_abs(&early, &a) > 0.01 && mean_abs(&early, &a) < mean_abs(&middle, &a));
    assert_eq!(apply(&e, &a, &a, 0.25), a);

    e.params.get_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
    assert_eq!(apply(&e, &a, &b, 0.49), a);
    assert_eq!(apply(&e, &a, &b, 0.5), b);
}

#[test]
fn earthquake_without_the_new_controls_keeps_its_zoom_even_at_zero_shake() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("earthquake").unwrap().instance();
    e.params.get_mut("shake").unwrap().value = ParamValue::Float(0.0);
    let blend = apply(&e, &a, &b, 0.4);
    let full = apply(&e, &a, &a, 0.5);
    e.params.get_mut("strength").unwrap().value = ParamValue::Float(50.0);
    let reduced = apply(&e, &a, &a, 0.5);
    assert!(mean_abs(&reduced, &a) > 0.0 && mean_abs(&reduced, &a) < mean_abs(&full, &a));

    e.params.remove("strength");
    e.params.remove("dissolve_duration");
    assert_eq!(apply(&e, &a, &a, 0.5), full);
    assert_eq!(apply(&e, &a, &b, 0.4), blend);
}

#[test]
fn flicker_blend_eases_during_the_last_hold() {
    let a = Image::filled(2, 2, [1.0, 0.0, 0.0, 1.0]);
    let b = Image::filled(2, 2, [0.0, 0.0, 1.0, 1.0]);
    let mut tr = timed_flicker(filmcraft_project::find_effect("flicker").unwrap().instance());
    tr.effect.param_mut("hold_frames").unwrap().value = ParamValue::Float(10.0);
    for reverse in [false, true] {
        tr.reverse = reverse;
        let share = |i: i64| {
            let [red, _, blue, _] = apply_timed(&tr, &a, &b, tr.start + Tick(i * 10), Tick(10), 1.0).get(0, 0);
            red.min(blue) / (red + blue)
        };
        assert!((share(50) - 0.4).abs() < 1e-5);
        assert!((share(57) - 0.2).abs() < 1e-5);
        assert!(share(59) < 0.04);
    }
}

#[test]
fn flicker_blends_opposite_shots_and_preserves_old_instances() {
    let a = Image::filled(2, 2, [1.0, 0.0, 0.0, 1.0]);
    let b = Image::filled(2, 2, [0.0, 0.0, 1.0, 1.0]);
    let mut e = filmcraft_project::find_effect("flicker").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("hold_frames");
    old.params.remove("blend");
    for p in [0.25, 0.5, 0.75] {
        let sample = |e: &EffectInstance| apply(e, &a, &b, p).get(0, 0);
        e.param_mut("blend").unwrap().value = ParamValue::Float(100.0);
        let selected = sample(&e);
        assert_eq!(selected, sample(&old));
        assert_ne!(selected[0] == 0.0, selected[2] == 0.0);
        e.param_mut("blend").unwrap().value = ParamValue::Float(0.0);
        let opposite = sample(&e);
        assert_eq!(opposite, [selected[2], 0.0, selected[0], 1.0]);
        e.param_mut("blend").unwrap().value = ParamValue::Float(60.0);
        let mixed = sample(&e);
        assert!(mixed[0] > 0.0 && mixed[2] > 0.0);
        assert!((mixed[0] - (selected[0] * 0.6 + opposite[0] * 0.4)).abs() < 1e-6);
    }
}

#[test]
fn legacy_wipe_controls_keep_old_instances_and_scale_the_border() {
    let (a, b) = (frame_a(), frame_b());
    for id in ["clock_wipe_legacy", "push_legacy"] {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        let mut old = e.clone();
        old.params.retain(|k, _| id == "push_legacy" && k == "direction");
        for p in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert_eq!(apply(&old, &a, &b, p), apply(&e, &a, &b, p), "{id} at {p}");
        }
        let green = [0.0, 1.0, 0.0, 1.0];
        e.param_mut("border_color").unwrap().value = ParamValue::Color(green);
        e.param_mut("border_width").unwrap().value = ParamValue::Float(12.0);
        let saved = serde_json::to_string(&e).unwrap();
        let reopened = serde_json::from_str(&saved).unwrap();
        let full = apply(&reopened, &a, &b, 0.5);
        let half = apply_scaled(&e, &a, &b, 0.5, 0.5);
        // The incoming half is on the right for Clock and left for Push.
        let at = |im: &Image, i| im.get(if id == "push_legacy" { W / 2 + i } else { W / 2 - 1 - i }, H / 4);
        assert_eq!(at(&full, 8), green);
        assert_eq!(at(&half, 3), green);
        assert_ne!(at(&half, 8), green);
        assert_eq!(apply(&e, &a, &b, 0.0), a);
        assert_eq!(apply(&e, &a, &b, 1.0), b);
    }
}

#[test]
fn legacy_clock_starts_at_each_compass_point_and_can_trim_the_sweep() {
    let mut e = filmcraft_project::find_effect("clock_wipe_legacy").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let quarter = apply(&e, &a, &b, 0.25);
    let half = apply(&e, &a, &b, 0.5);
    e.param_mut("start").unwrap().value = ParamValue::Float(25.0);
    e.param_mut("end").unwrap().value = ParamValue::Float(75.0);
    assert_eq!(apply(&e, &a, &b, 0.0), quarter);
    assert_eq!(apply(&e, &a, &b, 0.5), half);
    for direction in 0..8 {
        e.param_mut("direction").unwrap().value = ParamValue::Choice(direction);
        let out = apply(&e, &a, &b, 0.0);
        for (offset, source) in [(1.0, &b), (-1.0, &a)] {
            let (dx, dy) = ((direction as f32 + offset) * std::f32::consts::FRAC_PI_4).sin_cos();
            let x = (W as f32 * 0.5 + 20.0 * dx) as usize;
            let y = (H as f32 * 0.5 - 20.0 * dy) as usize;
            assert_eq!(out.get(x, y), source.get(x, y), "direction {direction}");
        }
    }
}

#[test]
fn glitch_interval_changes_the_pattern_without_retiming_the_cut() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("glitch").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("pattern_interval");
    for i in 0..=60 {
        let p = i as f32 / 60.0;
        assert_eq!(apply(&old, &a, &b, p), apply(&e, &a, &b, p));
    }
    let mut sample = |interval, p| {
        e.param_mut("pattern_interval").unwrap().value = ParamValue::Float(interval);
        apply(&e, &a, &b, p)
    };
    // At halfway, 190% and 200% are in the same interval. At 100%
    // and 50% the same playhead position has advanced to different patterns.
    assert_eq!(sample(190.0, 0.5), sample(200.0, 0.5));
    assert!(mean_abs(&sample(200.0, 0.5), &sample(100.0, 0.5)) > 1e-4);
    assert!(mean_abs(&sample(50.0, 0.5), &sample(100.0, 0.5)) > 1e-4);
    assert_eq!(sample(25.0, 0.0), a);
    assert_eq!(sample(400.0, 1.0), b);
}

#[test]
fn endpoints_are_exact_outgoing_and_incoming() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        assert_eq!(apply(&e, &a, &b, 0.0), a, "{} p=0 is A", d.id);
        assert_eq!(apply(&e, &a, &b, 1.0), b, "{} p=1 is B", d.id);
    }
}

#[test]
fn continuous_near_both_ends() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        let near_a = mean_abs(&apply(&e, &a, &b, 0.01), &a);
        let near_b = mean_abs(&apply(&e, &a, &b, 0.99), &b);
        assert!(near_a < 0.06, "{}: p=0.01 jumps away from A by {near_a}", d.id);
        assert!(near_b < 0.06, "{}: p=0.99 jumps away from B by {near_b}", d.id);
    }
}

#[test]
fn midpoint_is_a_real_transition_and_sane() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        for p in [0.3, 0.5, 0.7] {
            let m = apply(&e, &a, &b, p);
            assert_eq!((m.w, m.h), (W, H));
            assert!(m.px.iter().all(|v| v.is_finite()), "{} p={p}: non-finite", d.id);
            assert!(m.px.chunks(4).all(|c| (-1e-4..=1.0 + 1e-4).contains(&c[3])), "{} p={p}: alpha out of range", d.id);
            assert!(m.px.iter().all(|v| *v > -0.3 && *v < 50.0), "{} p={p}: wild values", d.id);
        }
        let m = apply(&e, &a, &b, 0.5);
        let (da, db) = (mean_abs(&m, &a), mean_abs(&m, &b));
        assert!(da > 0.005 && db > 0.005, "{}: midpoint equals one side (ΔA {da}, ΔB {db})", d.id);
    }
}

#[test]
fn roll_3d_revisits_both_shots_and_keeps_the_old_cube() {
    let mut e = filmcraft_project::find_effect("roll_3d").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let mut saved = e.clone();
    saved.params.retain(|id, _| matches!(id.as_str(), "direction" | "perspective"));
    // Original cube fingerprints. Blessing new transitions must not change these.
    for (p, hash) in [
        (0.25, "311215641c188a1b18a519173322117f3521b03521d4321f382f157d4a1faf4a1fd4461e2d3111664c1a8c4a19a64518"),
        (0.50, "0820400b294e4a171967131223527b34637c562d189a2c1b114d9b18539a593e1c9a3f1b07367a094191463f15673512"),
        (0.75, "092a560a2d5d13375e071e3d0c418c235c9471aa94082c5e0c4fad1057b72f75b708357509479f0a4dab0a4eae073271"),
    ] {
        assert!(fingerprint_delta(&fingerprint(&apply(&saved, &a, &b, p)), hash) <= 4);
    }
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let incoming = |e: &EffectInstance, f| {
        let c = apply(e, &a, &b, f as f32 / 30.).get(W / 2, H / 2);
        c[2] > c[0]
    };
    assert_eq!([7, 12, 15, 22].map(|f| incoming(&e, f)), [true, false, true, false]);
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(false);
    let mut prior_join = W / 2;
    for rolls in [1, 2, 3] {
        e.param_mut("rolls").unwrap().value = ParamValue::Float(rolls as f64);
        let forward = apply(&e, &a, &b, 0.5);
        let left = if rolls == 2 { a.get(0, 0) } else { b.get(0, 0) };
        let right = if rolls == 2 { b.get(0, 0) } else { a.get(0, 0) };
        assert_eq!(forward.get(8, 36), left);
        assert_eq!(forward.get(119, 36), right);
        let join = (0..W).find(|&x| forward.get(x, H / 2) == right).unwrap();
        assert!(join > prior_join, "{rolls} rolls: join {join} after {prior_join}");
        prior_join = join;
        if rolls == 2 {
            // The next incoming pass has started shortly after the cut.
            assert_eq!(apply(&e, &a, &b, 18.0 / 30.0).get(2, H / 2), b.get(0, 0));
        }
        e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(true);
        let reverse = apply(&e, &a, &b, 0.5);
        assert_eq!(reverse.get(8, 36), right);
        assert_eq!(reverse.get(119, 36), left);
        e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(false);
    }
}

#[test]
fn roll_3d_curvature_moves_the_join_without_changing_source_order() {
    let mut e = filmcraft_project::find_effect("roll_3d").unwrap().instance();
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(false);
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    // Check both sides of centre, including a return pass.
    for p in [0.5, 0.57] {
        let positions = [-100., 0., 100.].map(|amplitude| {
            e.param_mut("amplitude").unwrap().value = ParamValue::Float(amplitude);
            let image = apply(&e, &a, &b, p);
            let incoming = |x| image.get(x, H / 2)[2] > 0.5;
            assert_eq!(incoming(0), p == 0.5);
            let mut joins = (1..W).filter(|&x| incoming(x - 1) != incoming(x));
            let split = joins.next().expect("one seam");
            assert_eq!(joins.next(), None);
            split.abs_diff(W / 2)
        });
        assert!(positions[0] > positions[1] && positions[1] > positions[2], "p={p}, distances={positions:?}");
    }
    // The incoming shot covers both inset rails before the outgoing one returns.
    let full = apply(&e, &a, &b, 16. / 30.);
    for x in [2, W - 3] {
        assert_eq!(full.get(x, H / 2), b.get(x, H / 2));
    }
}

#[test]
fn roll_3d_blurs_a_moving_rail_without_separate_copies() {
    let mut e = filmcraft_project::find_effect("roll_3d").unwrap().instance();
    let rail = |pos| paint(640, 16, |x, _| [if (pos..pos + 1.).contains(&x) { 1.0 } else { 0.0 }, 0., 0., 1.]);
    let interior = rail(320.);
    let edge = rail(160.);
    let dark = paint(640, 16, |_, _| [0., 0., 0., 1.]);
    // The quarter-width marks of the two shots meet opposite screen edges
    // at this instant. Check each separately so we only measure one streak.
    for (a, b) in [(&interior, &interior), (&edge, &dark), (&dark, &edge)] {
        let frame = apply(&e, a, b, 0.5);
        let lit: Vec<usize> = (0..640).filter(|&x| frame.get(x, 8)[0] > 1e-4).collect();
        assert!(lit.len() > 2 && lit.windows(2).all(|pair| pair[1] == pair[0] + 1), "{lit:?}");
    }
    e.param_mut("angle").unwrap().value = ParamValue::Float(0.);
    e.param_mut("rolls").unwrap().value = ParamValue::Float(1.);
    e.param_mut("amplitude").unwrap().value = ParamValue::Float(0.);
    for h in [640, 600] {
        e.param_mut("motion_blur").unwrap().value = ParamValue::Float(50000.0 / h as f64);
        let rail = paint(16, h, |_, y| [if (160.0..161.0).contains(&y) { 1.0 } else { 0.0 }, 0., 0., 1.]);
        let frame = apply(&e, &rail, &rail, 0.5);
        let lit: Vec<usize> = (0..h).filter(|&y| frame.get(8, y)[0] > 1e-4).collect();
        assert!(lit.len() >= 20 && lit.windows(2).all(|pair| pair[1] == pair[0] + 1), "{lit:?}");
    }
}

#[test]
fn roll_3d_bends_across_the_join_and_can_expose_a_lower_track() {
    let mut e = filmcraft_project::find_effect("roll_3d").unwrap().instance();
    let a = paint(W, H, |x, _| [1., x / W as f32, 0., 1.]);
    let b = paint(W, H, |x, _| [0., x / W as f32, 1., 1.]);
    e.param_mut("angle").unwrap().value = ParamValue::Float(0.);
    e.param_mut("rolls").unwrap().value = ParamValue::Float(1.);
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(false);
    let frame = |e: &EffectInstance| apply(e, &a, &b, 0.5);
    let reflected = frame(&e);
    e.param_mut("edge_behavior").unwrap().value = ParamValue::Choice(0);
    let tiled = frame(&e);
    assert!(reflected.get(1, 36)[1] < 0.5 && tiled.get(1, 36)[1] > 0.5);
    e.param_mut("edge_behavior").unwrap().value = ParamValue::Choice(2);
    let pinched = frame(&e);
    assert_eq!(pinched.get(1, 44), [0.; 4]);
    assert_eq!(pinched.get(1, 28), [0.; 4]);
    assert_eq!(pinched.get(64, 8)[0], 1.);
    assert_eq!(pinched.get(64, 64)[2], 1.);
    e.param_mut("amplitude").unwrap().value = ParamValue::Float(0.);
    let straight = frame(&e);
    assert_eq!(straight.get(12, 44), b.get(12, 44));
    assert_eq!(straight.get(12, 28), a.get(12, 28));
    e.param_mut("amplitude").unwrap().value = ParamValue::Float(-100.);
    let enlarged = frame(&e);
    assert!(enlarged.get(12, 36)[1] > straight.get(12, 36)[1]);
    e.param_mut("motion_blur").unwrap().value = ParamValue::Float(100.);
    assert_eq!(frame(&e).px, enlarged.px);
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(true);
    assert!(frame(&e).px != enlarged.px);
}

#[test]
fn plateau_lift_preserves_old_steps_and_turns_from_below_to_the_left() {
    let mut e = filmcraft_project::find_effect("plateau_wipe").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let mut old = e.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "angle" | "plateaus" | "feather" | "border_width" | "border_color" | "antialias"));
    assert!(mean_abs(&apply(&e, &a, &b, 0.5), &apply(&old, &a, &b, 0.5)) > 0.02);
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    for p in [0.25, 0.5, 0.75] {
        assert!(apply(&e, &a, &b, p) == apply(&old, &a, &b, p));
    }
    e.param_mut("style").unwrap().value = ParamValue::Choice(1);
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(false);
    for id in ["wipe_feather", "lift_angle", "animate_angle", "lift_a", "lift_b"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    let straight = apply(&e, &a, &b, 0.5);
    assert_eq!(straight.get(64, 12), a.get(64, 12));
    assert_eq!(straight.get(64, 60), b.get(64, 60));
    e.param_mut("lift_angle").unwrap().value = ParamValue::Float(90.);
    let upright = apply(&e, &a, &b, 0.5);
    assert_eq!(upright.get(16, 36), b.get(16, 36));
    assert_eq!(upright.get(112, 36), a.get(112, 36));
    e.param_mut("reverse_angle").unwrap().value = ParamValue::Bool(true);
    let reverse = apply(&e, &a, &b, 0.5);
    assert_eq!(reverse.get(16, 36), a.get(16, 36));
    assert_eq!(reverse.get(112, 36), b.get(112, 36));
    e.param_mut("reverse_angle").unwrap().value = ParamValue::Bool(false);
    e.param_mut("lift_angle").unwrap().value = ParamValue::Float(0.);
    e.param_mut("animate_angle").unwrap().value = ParamValue::Float(90.);
    let diagonal = apply(&e, &a, &b, 0.5);
    assert_eq!(diagonal.get(20, 20), b.get(20, 20));
    assert_eq!(diagonal.get(108, 52), a.get(108, 52));
    e.param_mut("motion_blur").unwrap().value = ParamValue::Float(37.);
    assert!(apply(&e, &a, &b, 0.5) == diagonal);
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(true);
    assert!(apply(&e, &a, &b, 0.5) != diagonal);
}

#[test]
fn plateau_does_not_extend_a_bright_border_into_the_image() {
    let e = filmcraft_project::find_effect("plateau_wipe").unwrap().instance();
    let lines = paint(W, H, |x, y| {
        let l = if x < 1.0 || y < 1.0 || x > W as f32 - 1.0 || y > H as f32 - 1.0 { 1.0 } else { 0.0 };
        [l, l, l, 1.0]
    });
    for f in [7, 15, 22] {
        let pic = apply(&e, &lines, &lines, f as f32 / 30.);
        for x in 4..W - 4 {
            for y in 4..H - 4 {
                assert!(pic.get(x, y)[0] < 0.01, "border streak at {x}, {y} frame {f}");
            }
        }
    }
}

#[test]
fn plateau_lifts_are_independent_and_colorize_only_tints_the_soft_edge() {
    let mut e = filmcraft_project::find_effect("plateau_wipe").unwrap().instance();
    let a = paint(W, H, |x, y| [x / W as f32, y / H as f32, 0.5, 1.]);
    let b = a.clone();
    e.param_mut("blur_enabled").unwrap().value = ParamValue::Bool(false);
    for id in ["wipe_feather", "lift_angle", "animate_angle", "lift_a", "lift_b"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    let at = |e: &EffectInstance| apply(e, &a, &b, 0.5);
    for (id, y, still) in [("lift_a", 12, 60), ("lift_b", 60, 12)] {
        e.param_mut(id).unwrap().value = ParamValue::Float(100.);
        let image = at(&e);
        assert_ne!(image.get(38, y), a.get(38, y));
        assert_eq!(image.get(38, still), a.get(38, still));
        assert!(image.px.as_chunks::<4>().0.iter().all(|c| c[3] == 1.));
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    let clear = at(&e);
    e.param_mut("colorize").unwrap().value = ParamValue::Float(100.);
    assert!(clear == at(&e));
    e.param_mut("wipe_feather").unwrap().value = ParamValue::Float(50.);
    let tinted = at(&e);
    assert!(tinted.get(64, 36)[2] < 0.1);
    assert_eq!(tinted.get(64, 2), clear.get(64, 2));
}

#[test]
fn deterministic() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        assert_eq!(apply(&e, &a, &b, 0.37), apply(&e, &a, &b, 0.37), "{}", d.id);
    }
}

#[test]
fn halftone_wipe_reveals_separate_dots_before_they_merge() {
    let outgoing = Image::filled(W, H, [1.0, 0.0, 0.0, 1.0]);
    let incoming = Image::filled(W, H, [0.0, 0.0, 1.0, 1.0]);
    let mut effect = filmcraft_project::find_effect("halftone_wipe").unwrap().instance();
    let spacing = 24;
    effect.params.get_mut("dot_spacing").unwrap().value = ParamValue::Float(spacing as f64);
    let middle = apply(&effect, &outgoing, &incoming, 0.5);
    let (x, y) = (W / 2, H / 2);
    assert_eq!(middle.get(x, y), incoming.get(x, y));
    assert_eq!(middle.get(x + spacing, y), incoming.get(x + spacing, y));
    assert_eq!(middle.get(x + spacing / 2, y), outgoing.get(x + spacing / 2, y));
    let late = apply(&effect, &outgoing, &incoming, 0.9);
    assert_eq!(late.get(x + spacing / 2, y), incoming.get(x + spacing / 2, y));

    effect.params.get_mut("dot_spacing").unwrap().value = ParamValue::Float(128.0);
    for (width, height, scale) in [(256, 128, 1.0), (16, 8, 1.0 / 16.0)] {
        let a = Image::filled(width, height, outgoing.get(0, 0));
        let b = Image::filled(width, height, incoming.get(0, 0));
        let early = apply_scaled(&effect, &a, &b, 0.18, scale);
        let [red, _, blue, _] = early.get(width / 2, height / 2);
        assert!(blue > red, "the central dot should have appeared at {width}×{height}");
    }
}

#[test]
fn no_nan_on_degenerate_inputs() {
    let clear = Image::new(W, H);
    let (a, b) = (frame_a(), frame_b());
    let tiny_a = Image::filled(1, 1, [1.0, 0.0, 0.0, 1.0]);
    let tiny_b = Image::filled(1, 1, [0.0, 0.0, 1.0, 1.0]);
    let odd_a = Image::filled(3, 2, [0.5, 0.5, 0.0, 1.0]);
    let odd_b = Image::filled(3, 2, [0.0, 0.5, 0.5, 1.0]);
    for d in transitions() {
        let e = d.instance();
        for p in [f32::NAN, -1.0, 1e-6, 0.25, 0.5, 0.999_999, 2.0] {
            for (x, y) in [(&a, &clear), (&clear, &b), (&tiny_a, &tiny_b), (&odd_a, &odd_b)] {
                let m = apply(&e, x, y, p);
                assert!(m.px.iter().all(|v| v.is_finite()), "{} p={p} {}x{}", d.id, x.w, x.h);
            }
        }
        // a single-sided fade from nothing ends exactly on B
        assert_eq!(apply(&e, &clear, &b, 1.0), b);
    }
}

/// A non-default value for a parameter (to check every parameter is wired).
fn changed(def: &filmcraft_project::ParamDef) -> Option<ParamValue> {
    Some(match (&def.kind, &def.default) {
        (ParamKind::Float { min, max, .. }, ParamValue::Float(v)) => {
            let hi = if *max > 1e5 { v * 2.0 + 10.0 } else { *max };
            let target = if (hi - v).abs() > (v - min).abs() { v + (hi - v) * 0.5 } else { v - (v - min) * 0.5 };
            // pixel sizes are authored for 1080p; keep them meaningful on the small test frame
            ParamValue::Float(if def.id == "border_width" {
                6.0
            } else if matches!(&def.kind, ParamKind::Float { unit: "px", .. }) && *v > 20.0 {
                v * 0.25
            } else {
                target
            })
        }
        (ParamKind::Choice(opts), ParamValue::Choice(c)) => ParamValue::Choice((c + 1) % opts.len() as u32),
        (_, ParamValue::Bool(v)) => ParamValue::Bool(!v),
        (_, ParamValue::Color(c)) => ParamValue::Color([1.0 - c[0], 0.5, c[2] * 0.3, 1.0]),
        (ParamKind::Point, _) => ParamValue::Vec2(Vec2::new(12.0, 9.0)),
        (ParamKind::Angle, ParamValue::Float(v)) => ParamValue::Float(v + 70.0),
        _ => return None,
    })
}

#[test]
fn saved_burn_alpha_without_its_colour_keeps_the_old_orange() {
    // #6369: new Burn Alphas start black; one stored without `burn_color` burns as it did before
    let (a, b) = (frame_a(), frame_b());
    let fresh = filmcraft_project::find_effect("burn_alpha").unwrap().instance();
    let mut saved = fresh.clone();
    saved.params.remove("burn_color");
    let mut orange = fresh.clone();
    orange.params.get_mut("burn_color").unwrap().value = ParamValue::Color([1.0, 0.45, 0.1, 1.0]);
    for p in [0.35, 0.5, 0.65] {
        let s = apply(&saved, &a, &b, p);
        assert!(mean_abs(&s, &apply(&orange, &a, &b, p)) < 1e-6, "saved Burn Alpha at {p} doesn't burn orange");
    }
    assert!(
        [0.35, 0.5, 0.65].iter().any(|&p| mean_abs(&apply(&fresh, &a, &b, p), &apply(&orange, &a, &b, p)) > 1e-4),
        "a new Burn Alpha should not burn orange"
    );
}

#[test]
fn every_parameter_changes_the_picture() {
    let (a, b) = (frame_a(), frame_b());
    let mut failures = Vec::new();
    for d in transitions() {
        let mut base = d.instance();
        // make shape/border parameters observable on the small test frame
        let mut set = |id: &str, v: ParamValue| {
            if let Some(p) = base.params.get_mut(id) {
                p.value = v;
            }
        };
        if d.id == "shape_dissolve" {
            set("size", ParamValue::Float(16.0));
            set("shape", ParamValue::Choice(3));
        }
        for pd in &d.params {
            let Some(v) = changed(pd) else { continue };
            let mut base = base.clone();
            if d.id == "radial_wipe" {
                if pd.id == "corner" {
                    base.param_mut("style").unwrap().value = ParamValue::Choice(0);
                } else if pd.id == "angle" {
                    base.param_mut("roundness").unwrap().value = ParamValue::Float(0.);
                }
            }
            if d.id == "mosaic_transition" && !matches!(pd.id, "grid" | "block_size" | "dissolve") {
                base.param_mut("grid").unwrap().value = ParamValue::Choice(1);
                match pd.id {
                    "direction" | "variation" | "overlap" => base.param_mut("wipe").unwrap().value = ParamValue::Choice(1),
                    "center" => base.param_mut("wipe").unwrap().value = ParamValue::Choice(2),
                    "tint_color" | "tint_variation" => base.param_mut("tint_amount").unwrap().value = ParamValue::Float(65.0),
                    "outline_opacity" | "outline_color" => base.param_mut("outline_width").unwrap().value = ParamValue::Float(20.0),
                    "light_angle" | "light_strength" => base.param_mut("relief").unwrap().value = ParamValue::Float(80.0),
                    _ => {}
                }
            }
            if pd.id == "border_color"
                && let Some(bw) = base.params.get_mut("border_width")
            {
                bw.value = ParamValue::Float(6.0);
            }
            if d.id == "stretch_wipe" && pd.id == "angle" {
                base.param_mut("direction").unwrap().value = ParamValue::Choice(4);
            }
            if d.id == "roll_3d" && filmcraft_project::vtransition::cube_field(pd.id) {
                base.param_mut("style").unwrap().value = ParamValue::Choice(0);
            }
            if d.id == "plateau_wipe" {
                if filmcraft_project::vtransition::plateau_step_field(pd.id) {
                    base.param_mut("style").unwrap().value = ParamValue::Choice(0);
                }
                if pd.id == "tint" {
                    base.param_mut("colorize").unwrap().value = ParamValue::Float(100.);
                }
            }
            let base = base;
            let mut e = base.clone();
            e.params.get_mut(pd.id).unwrap().value = v;
            if pd.id == "border_width" {
                // a border only shows if it differs from the content
                if let Some(c) = e.params.get_mut("border_color") {
                    c.value = ParamValue::Color([0.0, 1.0, 0.0, 1.0]);
                }
            }
            // Hold Frames requires the timeline frame duration.
            let render = |effect: &EffectInstance, p: f32| {
                if d.id == "flicker" {
                    let tr = timed_flicker(effect.clone());
                    let t = tr.start + Tick((p * tr.duration.0 as f32).round() as i64);
                    apply_timed(&tr, &a, &b, t, Tick(10), 1.0)
                } else {
                    apply(effect, &a, &b, p)
                }
            };
            let differs = [0.2, 0.35, 0.5, 0.65, 0.8].iter().any(|&p| mean_abs(&render(&base, p), &render(&e, p)) > 1e-4);
            if !differs {
                failures.push(format!("{}.{}", d.id, pd.id));
            }
        }
    }
    assert!(failures.is_empty(), "parameters with no visible effect: {failures:?}");
}

#[test]
fn directions_differ() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions().filter(|d| d.param("direction").is_some()) {
        let mut renders = Vec::new();
        for dir in 0..4 {
            let mut e = d.instance();
            if d.id == "roll_3d" {
                e.params.remove("style"); // Cardinal directions belong to the saved cube.
            }
            e.params.get_mut("direction").unwrap().value = ParamValue::Choice(dir);
            if d.id == "mosaic_transition" {
                e.param_mut("grid").unwrap().value = ParamValue::Choice(1);
                e.param_mut("wipe").unwrap().value = ParamValue::Choice(1);
            }
            renders.push(apply(&e, &a, &b, 0.4));
        }
        assert!(mean_abs(&renders[1], &renders[3]) > 1e-3, "{}: East vs West identical", d.id);
    }
}

#[test]
fn wipe_border_and_centre() {
    let (a, b) = (frame_a(), frame_b());
    let def = filmcraft_project::find_effect("iris_round").unwrap();
    let mut e = def.instance();
    e.params.get_mut("border_width").unwrap().value = ParamValue::Float(3.0);
    e.params.get_mut("border_color").unwrap().value = ParamValue::Color([0.0, 1.0, 0.0, 1.0]);
    let m = apply(&e, &a, &b, 0.4);
    let green = m.px.chunks(4).filter(|c| c[1] > 0.9 && c[0] < 0.1 && c[2] < 0.1).count();
    assert!(green > 20, "border drawn ({green} px)");
    // centre at the top-left: the incoming clip shows there first
    let mut e = def.instance();
    e.params.get_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(0.0, 0.0));
    let m = apply(&e, &a, &b, 0.2);
    assert_eq!(m.get(1, 1), b.get(1, 1));
    assert_eq!(m.get(W - 2, H - 2), a.get(W - 2, H - 2));
    // half-resolution parameters scale with the image
    let half = apply_scaled(&def.instance(), &a, &b, 0.5, 0.5);
    assert!(half.px.iter().all(|v| v.is_finite()));
}

#[test]
fn mosaic_tile_grid_scales_and_keeps_the_pixel_grid_compatible() {
    let mut e = filmcraft_project::find_effect("mosaic_transition").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let pixels = apply(&e, &a, &b, 0.5);
    let mut old = e.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "block_size" | "dissolve"));
    assert_eq!(apply(&old, &a, &b, 0.5), pixels);
    e.param_mut("grid").unwrap().value = ParamValue::Choice(1);
    e.param_mut("dissolve").unwrap().value = ParamValue::Bool(false);
    for count in [1, 8, 100] {
        e.param_mut("tile_count").unwrap().value = ParamValue::Float(count as f64);
        for w in [400, 200] {
            let ramp = paint(w, 20, |x, _| [x / w as f32, 0.0, 0.0, 1.0]);
            let m = apply_scaled(&e, &ramp, &ramp, 0.5, w as f32 / 400.0);
            let changes = (1..w).filter(|&x| m.get(x, 4) != m.get(x - 1, 4)).count();
            assert_eq!(changes + 1, count, "width {w}");
        }
    }
}

#[test]
fn mosaic_relief_wraps_angles_before_subtracting() {
    let mut e = filmcraft_project::find_effect("mosaic_transition").unwrap().instance();
    e.param_mut("grid").unwrap().value = ParamValue::Choice(1);
    e.param_mut("relief").unwrap().value = ParamValue::Float(100.0);
    e.param_mut("light_strength").unwrap().value = ParamValue::Float(100.0);
    let (a, b) = (frame_a(), frame_b());
    let mut render = |light, rotation| {
        e.param_mut("light_angle").unwrap().value = ParamValue::Float(light);
        e.param_mut("tile_rotation").unwrap().value = ParamValue::Float(rotation);
        apply(&e, &a, &b, 0.5)
    };
    for light in [3e38, -3e38] {
        assert!(render(light, -light).px.iter().all(|v| v.is_finite()));
    }
    assert_eq!(render(405.0, -405.0), render(45.0, -45.0));
    assert_ne!(render(45.0, -45.0), render(-45.0, -45.0));
}

#[test]
fn mosaic_radial_origin_falls_back_per_axis_after_scaling() {
    let mut e = filmcraft_project::find_effect("mosaic_transition").unwrap().instance();
    e.param_mut("grid").unwrap().value = ParamValue::Choice(1);
    e.param_mut("wipe").unwrap().value = ParamValue::Choice(2);
    let (a, b) = (frame_a(), frame_b());
    let mut render = |x, y, scale| {
        e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(x, y));
        apply_scaled(&e, &a, &b, 0.4, scale)
    };
    let bad_x = render(1e300, 10.0, 1.0);
    assert!(bad_x.px.iter().all(|v| v.is_finite()));
    assert_eq!(bad_x, render(W as f64 / 2.0, 10.0, 1.0));
    assert_eq!(render(8.0, -3e38, 2.0), render(8.0, H as f64 / 4.0, 2.0));
    // Both coordinates fit individually, but their distance may overflow.
    assert!(render(3e38, -3e38, 1.0).px.iter().all(|v| v.is_finite()));
}

#[test]
fn mosaic_wipes_follow_the_selected_side_or_origin() {
    let mut e = filmcraft_project::find_effect("mosaic_transition").unwrap().instance();
    let a = Image::filled(160, 90, [1.0, 0.0, 0.0, 1.0]);
    let b = Image::filled(160, 90, [0.0, 0.0, 1.0, 1.0]);
    e.param_mut("grid").unwrap().value = ParamValue::Choice(1);
    e.param_mut("wipe").unwrap().value = ParamValue::Choice(1);
    let west = apply(&e, &a, &b, 0.5);
    assert_eq!(west.get(10, 45), b.get(10, 45));
    assert_eq!(west.get(150, 45), a.get(150, 45));
    e.param_mut("direction").unwrap().value = ParamValue::Choice(1);
    let east = apply(&e, &a, &b, 0.5);
    assert_eq!(east.get(10, 45), a.get(10, 45));
    e.param_mut("wipe").unwrap().value = ParamValue::Choice(2);
    e.param_mut("tile_shape").unwrap().value = ParamValue::Choice(1);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(10.0, 10.0));
    let radial = apply(&e, &a, &b, 0.4);
    assert_eq!(radial.get(10, 10), b.get(10, 10));
    assert_eq!(radial.get(145, 80), a.get(145, 80));
    assert_eq!(apply(&e, &a, &b, 0.0), a);
    assert_eq!(apply(&e, &a, &b, 1.0), b);
}

#[test]
fn modern_radial_iris_reveals_the_centre_and_keeps_the_pictures_registered() {
    let e = filmcraft_project::find_effect("radial_wipe").unwrap().instance();
    let a = paint(W, H, |x, y| [x / W as f32, y / H as f32, 0., 1.]);
    let b = paint(W, H, |x, y| [x / W as f32, y / H as f32, 1., 1.]);
    for f in [7, 15, 22] {
        let frame = apply(&e, &a, &b, f as f32 / 30.);
        assert_eq!(frame.get(64, 36), b.get(64, 36), "centre at {f}");
        for (x, y) in [(0, 0), (127, 0), (0, 71), (127, 71), (0, 36), (127, 36)] {
            assert_eq!(frame.get(x, y), a.get(x, y), "outer edge at {f}");
        }
        let vertical = if f == 22 { &b } else { &a };
        for y in [0, 71] {
            assert_eq!(frame.get(64, y), vertical.get(64, y), "vertical edge at {f}");
        }
        for (px, source) in frame.px.as_chunks::<4>().0.iter().zip(a.px.as_chunks::<4>().0) {
            // Feather coverage combines the same coordinates in floating point.
            assert!((px[0] - source[0]).abs() <= f32::EPSILON && (px[1] - source[1]).abs() <= f32::EPSILON);
        }
    }
    let mut tr = timed_flicker(e);
    tr.reverse = true;
    let closed = apply_timed(&tr, &a, &b, tr.start + Tick(300), Tick(20), 1.);
    assert_eq!(closed.get(64, 36), a.get(64, 36));
    assert_eq!(closed.get(0, 0), b.get(0, 0));
}

#[test]
fn modern_radial_iris_starts_clean_just_outside_the_frame() {
    let a = paint(1920, 480, |_, _| [1., 0., 0., 1.]);
    let b = paint(1920, 480, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("radial_wipe").unwrap().instance();
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(980., -1.));
    for roundness in [100., 40., 0.] {
        e.param_mut("roundness").unwrap().value = ParamValue::Float(roundness);
        let first = apply(&e, &a, &b, 0.001);
        assert!(first == a, "roundness {roundness} started at {:?}", first.get(980, 0));
        assert_eq!(apply(&e, &a, &b, 0.25).get(980, 0), b.get(980, 0));
    }
}

#[test]
fn modern_radial_iris_starts_clean_between_range_samples() {
    // The centre is between adjacent samples in both dimensions on the 48-interval grid.
    let a = paint(1152, 648, |_, _| [1., 0., 0., 1.]);
    let b = paint(1152, 648, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("radial_wipe").unwrap().instance();
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(588., 331.));
    for roundness in [100., 40., 0.] {
        e.param_mut("roundness").unwrap().value = ParamValue::Float(roundness);
        let first = apply(&e, &a, &b, 0.001);
        assert!(first == a, "roundness {roundness} started at {:?}", first.get(588, 331));
        assert_eq!(apply(&e, &a, &b, 0.25).get(588, 331), b.get(588, 331));
    }
}

#[test]
fn modern_radial_roundness_keeps_angle_and_older_corner_wipes() {
    let mut e = filmcraft_project::find_effect("radial_wipe").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let at = |e: &EffectInstance| apply(e, &a, &b, 0.5);
    let circle = at(&e);
    e.param_mut("roundness").unwrap().value = ParamValue::Float(0.);
    let square = at(&e);
    e.param_mut("angle").unwrap().value = ParamValue::Float(47.);
    assert!(mean_abs(&at(&e), &square) > 0.01);
    e.param_mut("roundness").unwrap().value = ParamValue::Float(100.);
    assert!(at(&e) == circle);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(20., 10.));
    assert_eq!(at(&e).get(20, 10), b.get(20, 10));
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    for corner in 0..4 {
        e.param_mut("corner").unwrap().value = ParamValue::Choice(corner);
        let mut old = e.clone();
        old.params.retain(|id, _| matches!(id.as_str(), "corner" | "feather" | "border_width" | "border_color" | "antialias"));
        for p in [0.25, 0.5, 0.75] {
            assert!(apply(&e, &a, &b, p) == apply(&old, &a, &b, p));
        }
    }
}

#[test]
fn linear_wipe_reveals_from_the_trailing_side() {
    let (a, b) = (frame_a(), frame_b());
    let e = filmcraft_project::find_effect("linear_wipe").unwrap().instance(); // 90° = left → right
    let m = apply(&e, &a, &b, 0.5);
    assert_eq!(m.get(2, 10), b.get(2, 10));
    assert_eq!(m.get(W - 3, 10), a.get(W - 3, 10));
}

#[test]
fn stretch_wipe_custom_angle_keeps_the_four_stored_directions() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("stretch_wipe").unwrap().instance();
    e.param_mut("stretch").unwrap().value = ParamValue::Float(5.0);
    let mut old = e.clone();
    old.params.remove("angle");
    for (dir, degrees) in [(0, 180.0), (1, 270.0), (2, 0.0), (3, 90.0)] {
        old.param_mut("direction").unwrap().value = ParamValue::Choice(dir);
        let expected = apply(&old, &a, &b, 0.4);
        e.param_mut("direction").unwrap().value = ParamValue::Choice(dir);
        e.param_mut("angle").unwrap().value = ParamValue::Float(45.0);
        assert_eq!(apply(&e, &a, &b, 0.4).px, expected.px);
        e.param_mut("direction").unwrap().value = ParamValue::Choice(4);
        e.param_mut("angle").unwrap().value = ParamValue::Float(degrees);
        assert!(mean_abs(&apply(&e, &a, &b, 0.4), &expected) < 1e-5, "{degrees}°");
    }
    // A diagonal cuts across both the top and bottom of the frame.
    e.param_mut("angle").unwrap().value = ParamValue::Float(45.0);
    let mid = apply(&e, &a, &b, 0.5);
    for x in [W / 2 - 10, W / 2 + 10] {
        assert_eq!(mid.get(x, 2), a.get(x, 2));
        assert_eq!(mid.get(x, H - 3), b.get(x, H - 3));
    }
}

#[test]
fn push_moves_frames_by_the_eased_distance() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("push").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    let m = apply(&e, &a, &b, 0.5); // eased 0.5 → half a frame, from the west
    for x in [4usize, 20, 28] {
        let want = b.get(x + W / 2, 12);
        let got = m.get(x, 12);
        assert!(want.iter().zip(got).all(|(p, q)| (p - q).abs() < 1e-3), "x={x}: {got:?} vs {want:?}");
    }
}

#[test]
fn liquid_distortion_can_retime_the_blend_without_retiming_the_warp() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("liquid_distortion").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("dissolve_duration");
    for i in 0..=30 {
        let p = i as f32 / 30.0;
        assert_eq!(apply(&old, &a, &b, p), apply(&e, &a, &b, p));
    }
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    for p in [5.0 / 30.0, 25.0 / 30.0] {
        let full = apply(&e, &a, &b, p);
        assert!(mean_abs(&full, &apply(&old, &a, &b, p)) > 0.01);
        // When both inputs are the same, the warp alone determines the result.
        assert!(mean_abs(&apply(&old, &a, &a, p), &apply(&e, &a, &a, p)) < 1e-6);
    }
    e.param_mut("amount").unwrap().value = ParamValue::Float(0.0);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
    assert!(mean_abs(&apply(&e, &a, &b, 0.49), &a) < 1e-6);
    assert!(mean_abs(&apply(&e, &a, &b, 0.5), &b) < 1e-6);
}

#[test]
fn legacy_radial_wipe_pivots_at_a_corner_and_keeps_old_edits_centred() {
    let mut e = filmcraft_project::find_effect("radial_wipe_legacy").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("direction");
    let old: EffectInstance = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    let clock = filmcraft_project::find_effect("clock_wipe_legacy").unwrap().instance();
    for (w, h) in [(128, 72), (72, 128)] {
        let a = Image::filled(w, h, [1.0, 0.0, 0.0, 1.0]);
        let b = Image::filled(w, h, [0.0, 0.0, 1.0, 1.0]);
        let mid = apply(&e, &a, &b, 0.5);
        // At half progress the boundary connects opposite corners, even off square.
        assert_eq!(mid.get(w / 4, h / 8), b.get(0, 0));
        assert_eq!(mid.get(3 * w / 4, 7 * h / 8), a.get(0, 0));
        for p in [0.25, 0.5, 0.75] {
            assert_eq!(apply(&old, &a, &b, p).px, apply(&clock, &a, &b, p).px);
        }
    }
    let (a, b) = (frame_a(), frame_b());
    for (direction, x, y) in [(0, W / 2, 1), (1, W - 2, H / 2), (2, W / 2, H - 2), (3, 1, H / 2)] {
        e.param_mut("direction").unwrap().value = ParamValue::Choice(direction);
        let early = apply(&e, &a, &b, 0.25);
        assert_eq!(early.get(x, y), b.get(x, y));
        assert_eq!(early.get(W - 1 - x, H - 1 - y), a.get(W - 1 - x, H - 1 - y));
    }
}

#[test]
fn kaleidoscope_samples_a_movable_center_independent_of_rotation() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("kaleidoscope").unwrap().instance();
    let mut old = e.clone();
    old.params.remove("center");
    old.params.remove("rotation");
    let original = apply(&old, &a, &b, 0.5);
    assert_eq!(apply(&e, &a, &b, 0.5).px, original.px);

    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(12.0, 9.0));
    let shifted = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&original, &shifted) > 1e-3);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(24.0, 18.0));
    assert_eq!(apply_scaled(&e, &a, &b, 0.5, 0.5).px, shifted.px);

    e.param_mut("rotation").unwrap().value = ParamValue::Float(17.0);
    let turned = apply_scaled(&e, &a, &b, 0.5, 0.5);
    assert!(mean_abs(&turned, &shifted) > 1e-3);
    e.param_mut("rotation").unwrap().value = ParamValue::Float(377.0);
    assert!(mean_abs(&apply_scaled(&e, &a, &b, 0.5, 0.5), &turned) < 1e-5);
}

#[test]
fn modern_and_legacy_ids_are_distinct_renders() {
    let (a, b) = (frame_a(), frame_b());
    for (modern, legacy) in [("push", "push_legacy"), ("clock_wipe", "clock_wipe_legacy"), ("cross_zoom", "cross_zoom_legacy"), ("whip", "whip_legacy")] {
        let m = apply(&filmcraft_project::find_effect(modern).unwrap().instance(), &a, &b, 0.4);
        let l = apply(&filmcraft_project::find_effect(legacy).unwrap().instance(), &a, &b, 0.4);
        assert!(mean_abs(&m, &l) > 1e-4, "{modern} vs {legacy}");
    }
    // the legacy dissolves keep their exact maths
    let e = filmcraft_project::find_effect("cross_dissolve_legacy").unwrap().instance();
    let m = apply(&e, &a, &b, 0.25);
    let want = a.clone().lerp(&b, 0.25);
    assert!(mean_abs(&m, &want) < 1e-6);
}

/// A jump cut (256×144): a static background with a 64×72 subject whose left edge is at `x0`;
/// flat colours, or a smooth texture on both (the subject's own texture moves with it).
fn jump_cut_frame(x0: f32, textured: bool) -> Image {
    let tex = |u: f32, v: f32, k: f32| {
        0.35 + 0.15 * (u * 0.21 * k).sin() * (v * 0.17).cos() + 0.1 * ((u + v) * 0.11 * k).sin() + 0.05 * (u * 0.53 - v * 0.31 * k).cos()
    };
    paint(256, 144, |x, y| {
        let inside = (x0..x0 + 64.0).contains(&x) && (36.0..108.0).contains(&y);
        let l = match (textured, inside) {
            (false, true) => 0.95,
            (false, false) => 0.3,
            (true, true) => 0.4 + tex(x - x0, y, 0.6),
            (true, false) => 0.6 * tex(x, y, 1.0),
        };
        [l, l * 0.9, l * 0.8, 1.0]
    })
}

#[test]
fn morph_cut_moves_the_subject_instead_of_double_exposing() {
    // the subject jumps 12 px between the shots; at the midpoint Morph Cut shows it once, 6 px
    // along, where a cross dissolve shows two half-bright copies
    let (a, b) = (jump_cut_frame(96.0, false), jump_cut_frame(108.0, false));
    let want = jump_cut_frame(102.0, false);
    let morph = apply(&filmcraft_project::find_effect("morph_cut").unwrap().instance(), &a, &b, 0.5);
    let dissolve = apply(&filmcraft_project::find_effect("cross_dissolve").unwrap().instance(), &a, &b, 0.5);
    // mean red error down a column through the subject's rows
    let column_err = |img: &Image, x: usize| (40..104).map(|y| (img.get(x, y)[0] - want.get(x, y)[0]).abs()).sum::<f32>() / 64.0;
    // uncovered background, both edges, the middle, background still to be covered
    for x in [98usize, 103, 134, 165, 170] {
        let (m, d) = (column_err(&morph, x), column_err(&dissolve, x));
        assert!(m < 0.12, "x={x}: morph off by {m} (dissolve {d})");
    }
    for x in [98usize, 170] {
        assert!(column_err(&dissolve, x) > 0.3, "x={x}: the dissolve ghosts here");
    }
    let (e_morph, e_dissolve) = (mean_abs(&morph, &want), mean_abs(&dissolve, &want));
    assert!(e_morph * 10.0 < e_dissolve, "morph {e_morph} vs dissolve {e_dissolve}");
    // the background away from the subject is left alone
    for (x, y) in [(8, 8), (40, 70), (220, 130)] {
        assert!(morph.get(x, y).iter().zip(a.get(x, y)).all(|(p, q)| (p - q).abs() < 1e-4), "({x}, {y})");
    }
}

#[test]
fn morph_cut_tracks_textured_subjects_and_follows_the_progress() {
    // detail on the subject and behind it: the morph lands much closer than the dissolve, at
    // the midpoint and a quarter of the way through
    for (p, from, to, at) in [(0.5f32, 96.0f32, 108.0f32, 102.0f32), (0.25, 96.0, 112.0, 100.0)] {
        let (a, b) = (jump_cut_frame(from, true), jump_cut_frame(to, true));
        let want = jump_cut_frame(at, true);
        let morph = apply(&filmcraft_project::find_effect("morph_cut").unwrap().instance(), &a, &b, p);
        let dissolve = a.clone().lerp(&b, p);
        let (e_morph, e_dissolve) = (mean_abs(&morph, &want), mean_abs(&dissolve, &want));
        assert!(e_morph * 2.0 < e_dissolve, "p={p}: morph {e_morph} vs dissolve {e_dissolve}");
    }
}

// ---------------------------------------------------------------------------------------------
// Golden fingerprints

fn fingerprint(img: &Image) -> String {
    let mut s = String::new();
    for by in 0..4 {
        for bx in 0..4 {
            let mut acc = [0.0f32; 3];
            let (x0, x1, y0, y1) = (bx * W / 4, (bx + 1) * W / 4, by * H / 4, (by + 1) * H / 4);
            for y in y0..y1 {
                for x in x0..x1 {
                    let c = img.get(x, y);
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as f32;
            for v in acc {
                s.push_str(&format!("{:02x}", ((v / n).clamp(0.0, 1.0) * 255.0).round() as u8));
            }
        }
    }
    s
}

fn golden_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/transitions/goldens.txt")
}

fn fingerprint_delta(got: &str, expected: &str) -> i32 {
    if got.len() != expected.len() {
        return 255;
    }
    let bytes = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0) as i32).collect::<Vec<_>>();
    bytes(got).iter().zip(bytes(expected)).map(|(x, y)| (x - y).abs()).max().unwrap_or(255)
}

#[test]
fn golden_fingerprints() {
    let (a, b) = (frame_a(), frame_b());
    let mut lines = Vec::new();
    for d in transitions() {
        let e = d.instance();
        for p in [0.25f32, 0.5, 0.75] {
            lines.push(format!("{} {p:.2} {}", d.id, fingerprint(&apply(&e, &a, &b, p))));
        }
    }
    let path = golden_path();
    if std::env::var_os("FILMCRAFT_BLESS").is_some() {
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).expect("goldens.txt (bless with FILMCRAFT_BLESS=1)");
    let want: std::collections::HashMap<(String, String), String> = want
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(((it.next()?.to_string(), it.next()?.to_string()), it.next()?.to_string()))
        })
        .collect();
    let mut bad = Vec::new();
    for l in &lines {
        let mut it = l.split_whitespace();
        let (id, p, got) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let Some(exp) = want.get(&(id.to_string(), p.to_string())) else {
            bad.push(format!("{id} {p}: no golden"));
            continue;
        };
        let worst = fingerprint_delta(got, exp);
        if worst > 4 {
            bad.push(format!("{id} {p}: max Δ {worst}"));
        }
    }
    assert!(bad.is_empty(), "transition goldens differ: {bad:?}");
}

/// Contact sheets for eyeballing: `FILMCRAFT_TRANSITION_SHEETS=<dir> cargo test -p filmcraft-render
/// contact_sheets -- --ignored` writes one PNG per folder (rows = transitions, columns = p).
#[test]
#[ignore]
fn contact_sheets() {
    let Some(dir) = std::env::var_os("FILMCRAFT_TRANSITION_SHEETS") else { return };
    let (cw, chh) = (192usize, 108usize);
    let a = paint(cw, chh, |x, y| {
        let u = x / cw as f32;
        let cell = cw as f32 / 8.0;
        let chk = if ((x / cell).floor() as i32 + (y / cell).floor() as i32) % 2 == 0 { 0.15 } else { 0.0 };
        [0.2 + 0.7 * u + chk, 0.1 + 0.3 * (y / chh as f32), 0.05 + chk, 1.0]
    });
    let b = paint(cw, chh, |x, y| {
        let v = y / chh as f32;
        let d = ((x - cw as f32 * 0.62).powi(2) + (y - chh as f32 * 0.4).powi(2)).sqrt();
        let disc = if d < chh as f32 * 0.22 { 0.6 } else { 0.0 };
        [0.05 + disc, 0.2 + 0.2 * v + disc, 0.4 + 0.5 * v, 1.0]
    });
    let ps = [0.1f32, 0.25, 0.4, 0.5, 0.6, 0.75, 0.9];
    let key = |d: &EffectDef| d.category.join("-").replace([' ', '&'], "");
    let mut folders: Vec<String> = transitions().map(key).collect();
    folders.dedup();
    for f in folders {
        let defs: Vec<_> = transitions().filter(|d| key(d) == f).collect();
        let (sw, sh) = (cw * ps.len(), chh * defs.len());
        let mut sheet = ::image::RgbaImage::new(sw as u32, sh as u32);
        for (r, d) in defs.iter().enumerate() {
            for (c, &p) in ps.iter().enumerate() {
                let m = apply(&d.instance(), &a, &b, p);
                let px = m.over_black_rgba8();
                for y in 0..chh {
                    for x in 0..cw {
                        let i = (y * cw + x) * 4;
                        sheet.put_pixel((c * cw + x) as u32, (r * chh + y) as u32, ::image::Rgba([px[i], px[i + 1], px[i + 2], 255]));
                    }
                }
            }
            eprintln!("{f}: row {r} = {}", d.id);
        }
        sheet.save(std::path::Path::new(&dir).join(format!("{f}.png"))).unwrap();
    }
}

/// The disc blur as it was before #1871: offsets worked out for every pixel.
fn disc_blur_per_pixel(img: &Image, x: f32, y: f32, r: f32, n: usize) -> [f32; 4] {
    if r < 0.5 || n <= 1 {
        return img.sample_bilinear_clamped(x, y);
    }
    let mut acc = [0.0; 4];
    for i in 0..n {
        let rr = r * ((i as f32 + 0.5) / n as f32).sqrt();
        let a = i as f32 * 2.399_963;
        let p = img.sample_bilinear_clamped(x + rr * a.cos(), y + rr * a.sin());
        for k in 0..4 {
            acc[k] += p[k];
        }
    }
    scale4(acc, 1.0 / n as f32)
}

/// #1871: offsets worked out once per frame give exactly the pixels the per-pixel version gave.
#[test]
fn disc_blur_with_shared_offsets_is_bit_identical() {
    let img = frame_b();
    for (r, n) in [(0.0, 24), (0.4, 24), (3.0, 8), (30.0, 24), (75.5, 48), (200.0, 48), (12.0, 1)] {
        let offsets = disc_offsets(r, n);
        for y in (0..H).step_by(7) {
            for x in (0..W).step_by(5) {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let a = disc_blur_per_pixel(&img, fx, fy, r, n);
                let b = disc_blur_with(&img, fx, fy, &offsets);
                assert_eq!(a.map(f32::to_bits), b.map(f32::to_bits), "r {r}, n {n}, at ({x}, {y})");
            }
        }
    }
}

/// #6334: a long Directional Blur smears a thin line evenly. With its samples capped at 40, a
/// 400 px streak sampled every 10 px or so and left copies of the line with dark gaps between.
#[test]
fn long_directional_blur_smears_a_thin_line_without_gaps() {
    let (w, x0) = (512usize, 256usize);
    let line = paint(w, 4, |x, _| if x as usize == x0 { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] });
    let mut e = transitions().find(|d| d.id == "directional_blur_transition").unwrap().instance();
    e.params.get_mut("blur").unwrap().value = ParamValue::Float(200.0);
    let m = apply(&e, &line, &line, 0.5);
    let row: Vec<f32> = (x0 - 100..=x0 + 100).map(|x| m.get(x, 2)[0]).collect();
    let (lo, hi) = row.iter().fold((f32::INFINITY, 0.0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    assert!(hi > 0.0, "the line vanished");
    assert!(lo >= 0.5 * hi, "the smear has gaps: darkest {lo}, brightest {hi}");
}

/// A smooth 256 × 256 frame for comparing two ways of blurring it.
fn smooth_frame() -> Image {
    paint(256, 256, |x, y| [0.5 + 0.4 * (x / 9.0).sin() * (y / 13.0).cos(), 0.5 + 0.4 * ((x + y) / 17.0).sin(), 0.3, 1.0])
}

/// Mean absolute difference over the disc of radius 90 about the frame centre, where every
/// sample of the zooms and turns below stays inside the frame.
fn disc_mean_abs(a: &Image, b: &Image) -> f32 {
    let (mut sum, mut count) = (0.0f32, 0usize);
    for y in 0..a.h {
        for x in 0..a.w {
            if (x as f32 + 0.5 - 128.0).hypot(y as f32 + 0.5 - 128.0) < 90.0 {
                let (p, q) = (a.get(x, y), b.get(x, y));
                sum += (0..4).map(|k| (p[k] - q[k]).abs()).sum::<f32>() / 4.0;
                count += 1;
            }
        }
    }
    sum / count as f32
}

/// #6334: a long zoom blur in two passes matches a zoom blur sampled densely in one.
#[test]
fn two_pass_zoom_blur_matches_a_dense_one() {
    let img = smooth_frame();
    let (c, k) = (128.0, 0.5);
    let two = zoom_frame(&img, c, c, k, 100, |x, y| (x, y));
    let dense = paint(256, 256, |x, y| zoom_blur(&img, x, y, c, c, k, 400));
    let off = disc_mean_abs(&two, &dense);
    assert!(off < 1.0 / 255.0, "two passes differ from the dense zoom by {off}");
    assert!(disc_mean_abs(&img, &dense) > 10.0 * off, "the zoom barely changed the frame");
}

/// #6334: a long spin blur in two passes matches a spin blur sampled densely in one.
#[test]
fn two_pass_spin_blur_matches_a_dense_one() {
    let img = smooth_frame();
    let (c, ang) = (128.0, 0.8);
    let two = spin_frame(&img, c, c, ang, 100, |x, y| (x, y));
    let dense = paint(256, 256, |x, y| spin_blur(&img, x, y, c, c, ang, 400));
    let off = disc_mean_abs(&two, &dense);
    assert!(off < 1.0 / 255.0, "two passes differ from the dense spin by {off}");
    assert!(disc_mean_abs(&img, &dense) > 10.0 * off, "the spin barely changed the frame");
}

/// #6334: at the frame edge a long two-pass line blur matches a dense one-pass blur of the
/// source. Its first pass once stopped at the edge, and the second pass smeared the blurred edge
/// pixels outwards into a bright band.
#[test]
fn two_pass_line_blur_matches_a_dense_one_at_the_edge() {
    let img = paint(512, 4, |x, _| if x as usize == 1 { [1.0; 4] } else { [0.0, 0.0, 0.0, 1.0] });
    let two = line_frame(&img, 200.0, 0.0, 200, |x, y| (x - 50.0, y));
    let dense = paint(512, 4, |x, y| line_blur(&img, x - 50.0, y, 200.0, 0.0, 401));
    for x in 0..4 {
        let (got, want) = (two.get(x, 2)[0], dense.get(x, 2)[0]);
        assert!(want > 0.0 && (got - want).abs() <= 0.25 * want, "x {x}: two passes {got}, dense {want}");
    }
}

/// `cargo test --release -p filmcraft-render --lib lens_blur_frame_time -- --ignored --nocapture`
#[test]
#[ignore]
fn lens_blur_frame_time() {
    let (w, h) = (1920, 1080);
    let img = paint(w, h, |x, y| [x / w as f32, y / h as f32, 0.5, 1.0]);
    let (r, n) = (30.0, 24);
    let time = |f: &dyn Fn() -> Image| {
        let t = std::time::Instant::now();
        let mut out = f();
        for _ in 0..4 {
            out = f();
        }
        (t.elapsed().as_secs_f64() * 1000.0 / 5.0, out)
    };
    let (before, a) = time(&|| paint(w, h, |x, y| disc_blur_per_pixel(&img, x, y, r, n)));
    let offsets = disc_offsets(r, n);
    let (after, b) = time(&|| paint(w, h, |x, y| disc_blur_with(&img, x, y, &offsets)));
    assert_eq!(a.px, b.px);
    eprintln!(
        "1080p disc blur of one picture, radius {r}, {n} samples: {before:.1} ms per pixel offsets, {after:.1} ms shared offsets ({:.2}x)",
        before / after
    );
}

/// #3086: on a text layer the typewriter grid and caret follow the text, not the whole frame.
#[test]
fn typewriter_cursor_stays_on_the_text_block() {
    let (x0, x1, y0, y1) = (40usize, 88usize, 30usize, 42usize);
    let layer = paint(W, H, |x, y| {
        let (xi, yi) = (x as usize, y as usize);
        if (x0..x1).contains(&xi) && (y0..y1).contains(&yi) { [0.3, 0.3, 0.3, 1.0] } else { [0.0; 4] }
    });
    let def = transitions().find(|d| d.id == "typewriter").unwrap();
    for rows in [1.0, 3.0] {
        let mut e = def.instance();
        e.params.get_mut("columns").unwrap().value = ParamValue::Float(8.0);
        e.params.get_mut("rows").unwrap().value = ParamValue::Float(rows);
        e.params.get_mut("cursor").unwrap().value = ParamValue::Bool(true);
        for p in [0.3, 0.6] {
            let m = apply(&e, &layer, &layer, p);
            let (mut cx0, mut cx1, mut cy0, mut cy1) = (usize::MAX, 0, usize::MAX, 0);
            for y in 0..H {
                for x in 0..W {
                    let i = (y * W + x) * 4;
                    let (o, s) = (&m.px[i..i + 4], &layer.px[i..i + 4]);
                    if s[3] == 0.0 {
                        assert!(o[3] == 0.0, "rows={rows} p={p}: transparent pixel ({x}, {y}) painted");
                    }
                    if o.iter().zip(s).any(|(a, b)| (a - b).abs() > 1e-4) {
                        (cx0, cx1, cy0, cy1) = (cx0.min(x), cx1.max(x + 1), cy0.min(y), cy1.max(y + 1));
                    }
                }
            }
            assert!(cx0 < cx1, "rows={rows} p={p}: no cursor visible");
            assert!(cx0 >= x0 && cx1 <= x1 && cy0 >= y0 && cy1 <= y1, "rows={rows} p={p}: cursor x{cx0}..{cx1} y{cy0}..{cy1} outside block");
            let max_h = ((y1 - y0) as f64 / rows).ceil() as usize;
            assert!(cy1 - cy0 <= max_h, "rows={rows} p={p}: cursor {} px tall, row is {max_h}", cy1 - cy0);
        }
    }
}

/// A white column one pixel wide at `x0` on opaque black, and an opaque black frame.
fn column_frames(w: usize, h: usize, x0: usize) -> (Image, Image) {
    let a = paint(w, h, |x, _| if x.floor() as usize == x0 { [1.0, 1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0, 1.0] });
    let b = paint(w, h, |_, _| [0.0, 0.0, 0.0, 1.0]);
    (a, b)
}

/// The lit pixels of row `y` (red above `floor`): first x, last x, and their values.
fn lit_run(img: &Image, y: usize, floor: f32) -> (usize, usize, Vec<f32>) {
    let lit: Vec<usize> = (0..img.w).filter(|&x| img.get(x, y)[0] > floor).collect();
    let (first, last) = (lit.first().copied().unwrap_or(0), lit.last().copied().unwrap_or(0));
    (first, last, (first..=last).map(|x| img.get(x, y)[0]).collect())
}

fn push_at(blur: f64) -> filmcraft_project::EffectInstance {
    let mut e = filmcraft_project::find_effect("push").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(blur);
    e
}

#[test]
fn timed_push_at_50_spans_half_a_frame() {
    // From the west, the middle of an 18 frame push: the eased speed is three frame widths per
    // transition, so half a frame of shutter smears the column over 96 × 3 × 0.5 / 18 = 8 px.
    let (a, b) = column_frames(96, 54, 24);
    let e = push_at(50.0);
    let width = |frames: f32| {
        let m = apply_framed(&e, &a, &b, 0.5, 1.0, Some(frames));
        let (first, last, _) = lit_run(&m, 20, 0.02);
        (last - first + 1) as f32
    };
    let w18 = width(18.0);
    assert!((7.0..=10.0).contains(&w18), "18 frames: smear {w18} px, want about 8");
    assert!(width(36.0) < w18, "a push twice as long moves half as far in one shutter");
}

#[test]
fn timed_push_is_one_smear_not_copies() {
    let (a, b) = column_frames(480, 54, 120);
    let m = apply_framed(&push_at(50.0), &a, &b, 0.5, 1.0, Some(18.0));
    let (first, last, run) = lit_run(&m, 20, 0.002);
    assert!(last - first >= 30, "the smear is {} px long", last - first + 1);
    let inner = &run[2..run.len() - 2];
    let mean = inner.iter().sum::<f32>() / inner.len() as f32;
    let darkest = inner.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(darkest > mean * 0.5, "gaps inside the smear: darkest {darkest}, mean {mean}");
}

#[test]
fn a_short_push_moving_further_than_its_samples_is_one_smear() {
    // 1920 px from the west at 50: the middle of a six or four frame Push moves 440 and 635 px while the shutter is
    // open, more than the samples a frame takes, so they land over two pixels apart.
    let (a, b) = column_frames(1920, 8, 480);
    for frames in [6.0, 4.0] {
        let (_, n) = push_shutter(&push_at(50.0), 0.5, Some(frames), 1920.0, 8.0);
        assert_eq!(n, MAX_BLUR_SAMPLES, "{frames} frames");
        let m = apply_framed(&push_at(50.0), &a, &b, 0.5, 1.0, Some(frames));
        let (first, last, run) = lit_run(&m, 4, 1e-4);
        assert!(last - first > 400, "{frames} frames: the smear is {} px long", last - first + 1);
        let inner = &run[2..run.len() - 2];
        let mean = inner.iter().sum::<f32>() / inner.len() as f32;
        let darkest = inner.iter().copied().fold(f32::INFINITY, f32::min);
        assert!(darkest > mean * 0.5, "{frames} frames: gaps inside the smear: darkest {darkest}, mean {mean}");
    }
}

#[test]
fn untimed_push_is_unchanged() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(50.0);
    assert_eq!(apply_framed(&e, &a, &b, 0.4, 1.0, None).px, apply_scaled(&e, &a, &b, 0.4, 1.0).px);
}

#[test]
fn samples_follow_the_distance() {
    assert_eq!(samples_for(0.0), 2);
    assert_eq!(samples_for(63.2), 65);
    assert_eq!(samples_for(1e9), MAX_BLUR_SAMPLES);
    assert_eq!(samples_for(f32::NAN), MAX_BLUR_SAMPLES);
}

#[test]
fn zero_or_bad_length_falls_back() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(50.0);
    let untimed = apply_framed(&e, &a, &b, 0.4, 1.0, None);
    for frames in [0.0, f32::NAN, -3.0, f32::INFINITY] {
        assert_eq!(apply_framed(&e, &a, &b, 0.4, 1.0, Some(frames)).px, untimed.px, "frames {frames}");
    }
    assert!(mean_abs(&apply_framed(&e, &a, &b, 0.4, 1.0, Some(18.0)), &untimed) > 1e-4, "a known length changes the blur");
}

#[test]
fn shutter_longer_than_the_transition_stays_in_range() {
    let (a, b) = (frame_a(), frame_b());
    let e = push_at(100.0);
    for p in [0.0, 0.5, 1.0] {
        let m = apply_framed(&e, &a, &b, p, 1.0, Some(1.0));
        assert!(m.px.iter().all(|v| v.is_finite()), "p {p}");
    }
}

/// The blur a transition takes in a full HD frame. It follows sizes and settings, not pictures.
fn blur_hd(id: &str, set: &[(&str, ParamValue)], p: f32, frames: f32) -> (f32, usize) {
    let mut e = filmcraft_project::find_effect(id).unwrap().instance();
    for (k, v) in set {
        e.params.get_mut(*k).unwrap().value = v.clone();
    }
    let blank = Image::new(0, 0);
    blur_at(&Tx { w: 1920, h: 1080, wf: 1920.0, hf: 1080.0, ..Tx::new(&e, &blank, &blank, p, 1.0, Some(frames)) })
}

#[test]
fn an_earthquake_samples_its_shake_not_the_frame() {
    let n = |shake: f64| blur_hd("earthquake", &[("shake", ParamValue::Float(shake))], 0.3, 18.0).1;
    // a picture that crossed the frame in the same time would move this far in one shutter
    let frame_wide = samples_for(0.5 / 18.0 * 3.0 * 1920.0);
    assert!(n(5.0) * 4 < frame_wide, "a 5 px shake takes {} samples, a frame-wide move {frame_wide}", n(5.0));
    assert!(n(5.0) < n(200.0), "5 px: {}, 200 px: {}", n(5.0), n(200.0));
}

#[test]
fn a_film_roll_samples_the_side_it_rolls_along() {
    // direction 0 rolls along the height (1080 px), direction 1 along the width (1920 px)
    let n = |direction: u32| blur_hd("film_roll", &[("direction", ParamValue::Choice(direction))], 0.5, 18.0).1;
    assert!(n(0) < n(1), "along 1080 px: {}, along 1920 px: {}", n(0), n(1));
}

#[test]
fn slices_take_samples_only_while_they_move() {
    let n = |p: f32| blur_hd("slice", &[], p, 18.0).1;
    assert!(n(0.03) < n(0.6), "barely moving: {}, at speed: {}", n(0.03), n(0.6));
}

#[test]
fn every_transition_keeps_its_contract_with_a_real_shutter() {
    let (a, b) = (frame_a(), frame_b());
    for d in transitions() {
        let e = d.instance();
        for frames in [Some(18.0), Some(2.0)] {
            let at = |p: f32| apply_framed(&e, &a, &b, p, 1.0, frames);
            assert_eq!(at(0.0), a, "{} {frames:?}: p=0 is A", d.id);
            assert_eq!(at(1.0), b, "{} {frames:?}: p=1 is B", d.id);
            for p in [1e-6, 0.3, 0.5, 0.7, 0.999_999] {
                let m = at(p);
                assert!(m.px.iter().all(|v| v.is_finite()), "{} {frames:?} p={p}: non-finite", d.id);
                assert!(m.px.chunks(4).all(|c| (-1e-4..=1.0 + 1e-4).contains(&c[3])), "{} {frames:?} p={p}: alpha out of range", d.id);
                assert!(m.px.iter().all(|v| *v > -0.3 && *v < 50.0), "{} {frames:?} p={p}: wild values", d.id);
            }
            assert_eq!(at(0.37), at(0.37), "{} {frames:?}: not deterministic", d.id);
            let m = at(0.5);
            let (da, db) = (mean_abs(&m, &a), mean_abs(&m, &b));
            assert!(da > 0.005 && db > 0.005, "{} {frames:?}: midpoint equals one side (ΔA {da}, ΔB {db})", d.id);
        }
        // the first and last frames of an 18 frame transition stay close to the clips
        let near_a = mean_abs(&apply_framed(&e, &a, &b, 0.01, 1.0, Some(18.0)), &a);
        let near_b = mean_abs(&apply_framed(&e, &a, &b, 0.99, 1.0, Some(18.0)), &b);
        assert!(near_a < 0.06 && near_b < 0.06, "{}: jumps at the ends (A {near_a}, B {near_b})", d.id);
    }
}

#[test]
fn a_timed_slide_is_one_smear_that_shortens_with_length() {
    // Slide moves only the incoming picture: a white column on B, black A.
    let (column, black) = column_frames(480, 54, 120);
    let mut e = filmcraft_project::find_effect("slide").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1); // along x
    let run = |frames: f32| lit_run(&apply_framed(&e, &black, &column, 0.5, 1.0, Some(frames)), 20, 0.002);
    let (first, last, values) = run(18.0);
    assert!(last - first >= 20, "the smear is {} px long", last - first + 1);
    let inner = &values[2..values.len() - 2];
    let mean = inner.iter().sum::<f32>() / inner.len() as f32;
    let darkest = inner.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(darkest > mean * 0.5, "gaps inside the smear: darkest {darkest}, mean {mean}");
    let (first36, last36, _) = run(36.0);
    assert!(last36 - first36 < last - first, "36 frames: {} px, 18 frames: {} px", last36 - first36 + 1, last - first + 1);
}

#[test]
fn a_spring_that_turns_back_leaves_no_gaps_in_its_smear() {
    // At a full bounce the spring is fast in one part of the shutter and turns back in another: samples spread for the
    // whole path's length lie too far apart in the fast part.
    let (column, black) = column_frames(480, 8, 250);
    let mut e = filmcraft_project::find_effect("spring_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("bounce").unwrap().value = ParamValue::Float(100.0);
    for step in 4..15 {
        let p = step as f32 / 18.0;
        let (first, last, v) = lit_run(&apply_framed(&e, &black, &column, p, 1.0, Some(18.0)), 4, 1e-4);
        let peak = |r: std::ops::Range<usize>| v[r].iter().copied().fold(0.0f32, f32::max);
        let gaps: Vec<usize> = (3..v.len().saturating_sub(3)).filter(|&i| v[i] < 0.4 * peak(i - 3..i).min(peak(i + 1..i + 4))).map(|i| first + i).collect();
        assert!(gaps.is_empty(), "at {p}: gaps at {gaps:?} in {first}..={last}");
    }
}

#[test]
fn turning_cards_blur_more_in_a_shorter_transition() {
    let (a, b) = (frame_a(), frame_b());
    for id in ["flip_motion", "roll", "spin_motion"] {
        let def = filmcraft_project::find_effect(id).unwrap();
        let (mut sharp, mut blurred) = (def.instance(), def.instance());
        sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
        blurred.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
        let still = apply_framed(&sharp, &a, &b, 0.4, 1.0, Some(9.0));
        let blur = |frames: f32| mean_abs(&apply_framed(&blurred, &a, &b, 0.4, 1.0, Some(frames)), &still);
        let (short, long) = (blur(9.0), blur(36.0));
        assert!(long > 0.0, "{id}: no blur at 36 frames");
        assert!(short > long * 1.5, "{id}: 9 frames differ from sharp by {short}, 36 frames by {long}");
    }
}

/// The lit pixels of row `y` between the first and the last, two in from each end, as (pixels from first to last,
/// darkest, mean): a smear has no dark pixel in it, a row of copies has.
fn smear(img: &Image, y: usize) -> (usize, f32, f32) {
    let (first, last, run) = lit_run(img, y, 1e-4);
    if last - first < 5 {
        return (last - first, 1.0, 1.0);
    }
    let inner = &run[2..run.len() - 2];
    (last - first, inner.iter().copied().fold(f32::INFINITY, f32::min), inner.iter().sum::<f32>() / inner.len() as f32)
}

#[test]
fn a_timed_block_motion_is_one_smear_not_copies() {
    // One lane of six blocks along x. A block crosses the frame in under half of the transition, so in one shutter of
    // an 18 frame transition it goes tens of pixels.
    let (column, black) = column_frames(480, 8, 100);
    let mut e = filmcraft_project::find_effect("block_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1);
    let mut longest = 0;
    for step in 1..18 {
        let p = step as f32 / 18.0;
        let (length, darkest, mean) = smear(&apply_framed(&e, &column, &black, p, 1.0, Some(18.0)), 4);
        longest = longest.max(length);
        assert!(darkest > mean * 0.1, "at {p}: gaps inside a smear of {length} px: darkest {darkest}, mean {mean}");
    }
    assert!(longest >= 20, "the column never went far in one shutter: {longest} px at most");
}

#[test]
fn a_timed_motion_camera_blurs_more_in_a_shorter_transition() {
    let (a, b) = (frame_a(), frame_b());
    let def = filmcraft_project::find_effect("motion_camera").unwrap();
    let (mut sharp, mut blurred) = (def.instance(), def.instance());
    sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    blurred.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    let still = apply_framed(&sharp, &a, &b, 0.4, 1.0, Some(9.0));
    let blur = |frames: f32| mean_abs(&apply_framed(&blurred, &a, &b, 0.4, 1.0, Some(frames)), &still);
    let (short, long) = (blur(9.0), blur(36.0));
    assert!(long > 0.0, "no blur at 36 frames");
    assert!(short > long * 1.5, "9 frames differ from sharp by {short}, 36 frames by {long}");
}

/// The shutter samples of a timed, blurred Motion Camera mix A into B where its Dissolve
/// Position puts the dissolve (#6391), not at a fixed share of the transition.
#[test]
fn a_timed_motion_camera_blur_follows_the_dissolve_position() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("motion_camera").unwrap().instance();
    e.param_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    let at = |e: &EffectInstance| apply_framed(e, &a, &b, 0.25, 1.0, Some(9.0));
    let centred = at(&e);
    e.param_mut("dissolve_position").unwrap().value = ParamValue::Float(0.0);
    assert!(mean_abs(&at(&e), &centred) > 0.01);
}

/// An open shutter never shows both shots of a cut: with no dissolve, each frame is the shot on its own side.
#[test]
fn a_cut_without_a_dissolve_is_not_mixed_by_the_shutter() {
    let a = paint(W, H, |_, _| [1.0, 0.0, 0.0, 1.0]);
    let b = paint(W, H, |_, _| [0.0, 0.0, 1.0, 1.0]);
    let mut mixed = Vec::new();
    for id in ["motion_camera", "earthquake"] {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
        e.param_mut("motion_blur").unwrap().value = ParamValue::Float(100.0);
        // the cut is at 0.5, and the shutter of one of 18 frames is open across it on both of these
        for (p, shown) in [(0.49, &a), (0.51, &b)] {
            let off = mean_abs(&apply_framed(&e, &a, &b, p, 1.0, Some(18.0)), shown);
            if off >= 1e-4 {
                mixed.push((id, p, off));
            }
        }
    }
    assert!(mixed.is_empty(), "the other shot shows at {mixed:?}");
}

/// The dark pixels of row `y` with lit ones close by on both sides: the gaps between copies of a picture.
fn gaps(img: &Image, y: usize) -> Vec<usize> {
    let v: Vec<f32> = (0..img.w).map(|x| img.get(x, y)[0]).collect();
    let peak = |r: std::ops::Range<usize>| v[r].iter().copied().fold(0.0f32, f32::max);
    (16..v.len().saturating_sub(16)).filter(|&i| v[i] < 0.05 * peak(i - 16..i).min(peak(i + 1..i + 17))).collect()
}

/// `id` over a white column at `x0` of a black frame of `w` × `h`, at the progresses `at` of a transition of `frames`
/// frames: where the samples of a shutter are capped, they still leave no gaps in the streak.
fn assert_capped_streak(id: &str, params: &[(&str, f64)], (w, h, x0): (usize, usize, usize), frames: f32, at: &[f32]) {
    let (column, _) = column_frames(w, h, x0);
    let mut e = filmcraft_project::find_effect(id).unwrap().instance();
    for (name, v) in params {
        e.params.get_mut(*name).unwrap().value = ParamValue::Float(*v);
    }
    if let Some(direction) = e.params.get_mut("direction") {
        direction.value = ParamValue::Choice(1); // along x
    }
    for &p in at {
        let (_, n) = blur_at(&Tx::new(&e, &column, &column, p, 1.0, Some(frames)));
        assert_eq!(n, MAX_BLUR_SAMPLES, "{id} at {p}: the samples are not capped");
        let dark = gaps(&apply_framed(&e, &column, &column, p, 1.0, Some(frames)), h / 2);
        assert!(dark.is_empty(), "{id} at {p}: {} dark pixels inside the streak, the first at {}", dark.len(), dark[0]);
    }
}

#[test]
fn a_block_motion_faster_than_its_samples_leaves_no_gaps() {
    assert_capped_streak("block_motion", &[("motion_blur", 50.0)], (1920, 8, 480), 4.0, &[0.3, 0.4]);
}

/// Where the outgoing picture is transparent (none at the start of a clip, or a small one) the blocks of the incoming one
/// are seen through its blocks: they leave no gaps either, whether the block above them moves or not.
#[test]
fn a_block_motion_from_a_transparent_picture_leaves_no_gaps() {
    let (column, _) = column_frames(1920, 8, 480);
    let none = Image::new(1920, 8);
    let mut e = filmcraft_project::find_effect("block_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1);
    for p in [0.3, 0.4] {
        let (_, n) = blur_at(&Tx::new(&e, &none, &column, p, 1.0, Some(4.0)));
        assert_eq!(n, MAX_BLUR_SAMPLES, "at {p}: the samples are not capped");
        let out = apply_framed(&e, &none, &column, p, 1.0, Some(4.0));
        assert!((0..1920).any(|x| out.get(x, 4)[0] > 0.0), "at {p}: the column is not in the frame");
        let dark = gaps(&out, 4);
        assert!(dark.is_empty(), "at {p}: {} dark pixels inside the streak, the first at {}", dark.len(), dark[0]);
    }
}

/// A block at rest hides all of what goes past below it, up to its edge, and the two never add up to more than white.
#[test]
fn a_block_at_rest_covers_the_blocks_below_it_up_to_its_edge() {
    let black = paint(1920, 8, |_, _| [0.0, 0.0, 0.0, 1.0]);
    let white = paint(1920, 8, |_, _| [1.0; 4]);
    let mut e = filmcraft_project::find_effect("block_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1);
    let mut sharp = e.clone();
    sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    let mut at_rest = 0;
    for p in (4..20).map(|i| i as f32 * 0.025) {
        if blur_at(&Tx::new(&e, &black, &white, p, 1.0, Some(4.0))).1 != MAX_BLUR_SAMPLES {
            continue;
        }
        let out = apply_framed(&e, &black, &white, p, 1.0, Some(4.0));
        let times: Vec<Image> = (-17..=17).map(|k| apply_framed(&sharp, &black, &white, p + k as f32 / 256.0, 1.0, Some(4.0))).collect();
        for x in 0..1920 {
            if times.iter().all(|t| t.get(x, 4) == [0.0, 0.0, 0.0, 1.0]) {
                at_rest += 1;
                assert!(out.get(x, 4)[0] < 1e-4, "at {p}: {} of the white blocks shows at {x}", out.get(x, 4)[0]);
            }
        }
        let bright = apply_framed(&e, &white, &white, p, 1.0, Some(4.0));
        assert!(bright.px.iter().all(|v| *v < 1.0 + 1e-4), "at {p}: brighter than white");
    }
    assert!(at_rest > 0, "no block is at rest while others move");
}

/// A block at rest stays as sharp as it is while blocks of the other picture go past below it.
#[test]
fn a_block_at_rest_stays_sharp_under_capped_samples() {
    let (column, _) = column_frames(1920, 8, 1760);
    let mut e = filmcraft_project::find_effect("block_motion").unwrap().instance();
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(50.0);
    e.params.get_mut("direction").unwrap().value = ParamValue::Choice(1); // to the left: this block goes last
    let mut sharp = e.clone();
    sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    let mut at_rest = 0;
    for p in (4..20).map(|i| i as f32 * 0.025) {
        // the shutter is open for an eighth of the four frames: the column is where it was in all of that time
        let still = |k: i32| apply_framed(&sharp, &column, &column, p + k as f32 / 256.0, 1.0, Some(4.0)).get(1760, 4)[0] == 1.0;
        let capped = blur_at(&Tx::new(&e, &column, &column, p, 1.0, Some(4.0))).1 == MAX_BLUR_SAMPLES;
        if !capped || !(-17..=17).all(still) {
            continue;
        }
        at_rest += 1;
        let out = apply_framed(&e, &column, &column, p, 1.0, Some(4.0));
        assert!((out.get(1760, 4)[0] - 1.0).abs() < 1e-4, "at {p}: the column at rest is {}", out.get(1760, 4)[0]);
    }
    assert!(at_rest > 0, "the column is never at rest while other blocks move");
}

#[test]
fn a_motion_camera_faster_than_its_samples_leaves_no_gaps() {
    assert_capped_streak("motion_camera", &[("motion_blur", 100.0), ("zoom", 200.0), ("rotation", 0.0)], (1920, 8, 1500), 2.0, &[0.3, 0.5, 0.7]);
}

/// A shutter too short to tell its samples apart takes one, however many a huge turn asks for.
#[test]
fn a_motion_camera_with_a_shutter_too_short_to_sample_draws_one_picture() {
    let (column, _) = column_frames(1920, 8, 960);
    let mut e = filmcraft_project::find_effect("motion_camera").unwrap().instance();
    e.params.get_mut("rotation").unwrap().value = ParamValue::Float(10_000_000.0);
    let mut sharp = e.clone();
    sharp.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.0);
    e.params.get_mut("motion_blur").unwrap().value = ParamValue::Float(0.1);
    assert_eq!(blur_at(&Tx::new(&e, &column, &column, 0.5, 1.0, Some(200.0))).1, MAX_BLUR_SAMPLES);
    let out = apply_framed(&e, &column, &column, 0.5, 1.0, Some(200.0));
    let still = apply_framed(&sharp, &column, &column, 0.5, 1.0, Some(200.0));
    // the column stands where the camera turns, so it is in both pictures: black against black would prove nothing
    assert!(still.px.chunks(4).any(|p| p[0] > 0.5), "the column is not in the frame");
    let apart = out.px.iter().zip(&still.px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(apart < 1e-3, "{apart} from the picture without blur");
}

#[test]
fn an_earthquake_faster_than_its_samples_leaves_no_gaps() {
    assert_capped_streak("earthquake", &[("motion_blur", 100.0), ("shake", 400.0)], (1200, 1000, 600), 12.0, &[0.35, 0.5, 0.65]);
}
