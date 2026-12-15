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
fn flare_components_and_underlying_dissolve_can_be_isolated() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("flare").unwrap().instance();
    let lights = [("flash", 50.0), ("flare", 65.0), ("halo", 75.0), ("reflections", 60.0), ("fog", 45.0)];
    for (id, value) in lights {
        assert_eq!(e.f64_at(id, Tick::ZERO), value, "{id}");
        e.param_mut(id).unwrap().value = ParamValue::Float(0.0);
    }
    assert_eq!(e.f64_at("dissolve_duration", Tick::ZERO), 45.0);
    let neutral = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&neutral, &a.clone().lerp(&b, 0.5)) < 1e-6);
    let mut isolated = Vec::new();
    for (id, _) in lights {
        let mut only = e.clone();
        only.param_mut(id).unwrap().value = ParamValue::Float(100.0);
        let mid = apply(&only, &a, &b, 0.5);
        assert!(mean_abs(&mid, &neutral) > 1e-4, "{id}");
        assert!(isolated.iter().all(|previous| mean_abs(previous, &mid) > 1e-4), "{id}");
        isolated.push(mid);
    }
    assert_eq!(apply(&e, &a, &b, 0.25), a);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    assert!(mean_abs(&apply(&e, &a, &b, 0.25), &a) > 0.01);
}

#[test]
fn new_flare_crosses_upwards_and_older_edits_keep_the_original_light() {
    let dark = Image::filled(W, H, [0.0, 0.0, 0.0, 1.0]);
    let mut e = filmcraft_project::find_effect("flare").unwrap().instance();
    let peak = |e: &EffectInstance, p| {
        let image = apply(e, &dark, &dark, p);
        let i = image.px.as_chunks::<4>().0.iter().enumerate().max_by(|(_, a), (_, b)| a[0].total_cmp(&b[0])).unwrap().0;
        (i % W, i / W)
    };
    let (x0, y0) = peak(&e, 0.3);
    let (x1, y1) = peak(&e, 0.7);
    assert!(x0 < x1 && y0 > y1);
    e.params.clear();
    assert_eq!(e.f64_at("angle", Tick::ZERO), 20.0);
    assert_eq!(e.f64_at("dissolve_duration", Tick::ZERO), 40.0);
    assert!(peak(&e, 0.3).1 < peak(&e, 0.7).1);
    let mut explicit = e.def().unwrap().instance();
    for (key, value) in [("angle", 20.0), ("dissolve_duration", 40.0), ("flash", 0.0), ("flare", 100.0), ("halo", 100.0), ("reflections", 100.0), ("fog", 0.0)]
    {
        explicit.param_mut(key).unwrap().value = ParamValue::Float(value);
    }
    let (a, b) = (frame_a(), frame_b());
    for p in [0.2, 0.4, 0.5, 0.7] {
        assert_eq!(apply(&e, &a, &b, p), apply(&explicit, &a, &b, p));
    }
}

#[test]
fn flash_easing_moves_the_peak_and_overlap_together() {
    let (a, b) = (Image::filled(8, 4, [1.0, 0.0, 0.0, 1.0]), Image::filled(8, 4, [0.0, 0.0, 1.0, 1.0]));
    let mut e = filmcraft_project::find_effect("flash").unwrap().instance();
    let at = |e: &EffectInstance, frame: i32| apply(e, &a, &b, frame as f32 / 30.0).get(0, 0);
    // Only the flash contributes green. With intensity off, inspect the shots underneath.
    assert!(at(&e, 12)[1] > 0.8 && at(&e, 15)[1] < 0.1);
    e.param_mut("intensity").unwrap().value = ParamValue::Float(0.0);
    let early = at(&e, 11);
    let late = at(&e, 12);
    assert!(early[0] > early[2] && early[2] > 0.0);
    assert!(late[2] > late[0] && late[0] > 0.0);
    assert_eq!(at(&e, 15), b.get(0, 0));
    e.param_mut("ease_out").unwrap().value = ParamValue::Float(50.0);
    assert_eq!(at(&e, 12), a.get(0, 0));
    e.param_mut("ease_out").unwrap().value = ParamValue::Float(80.0);
    assert_eq!(at(&e, 12), late);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
    assert_eq!(at(&e, 11), a.get(0, 0));
    assert_eq!(at(&e, 12), b.get(0, 0));

    e.params.retain(|key, _| matches!(key.as_str(), "intensity" | "color"));
    assert_eq!(at(&e, 12), a.get(0, 0));
    assert!((at(&e, 15)[2] - 0.5).abs() < 1e-6);
    e.param_mut("intensity").unwrap().value = ParamValue::Float(100.0);
    assert_eq!(at(&e, 15), [1.0; 4]);
}

#[test]
fn glow_screen_limits_the_light_and_can_isolate_highlights_before_blurring() {
    let dark = Image::filled(W, H, [0.1, 0.1, 0.1, 1.0]);
    let b = frame_b();
    let mut e = filmcraft_project::find_effect("glow").unwrap().instance();
    assert_eq!(apply(&e, &dark, &b, 7.0 / 30.0), dark);
    assert_eq!(apply(&e, &dark, &b, 22.0 / 30.0), b);
    let mid = |e: &EffectInstance, img: &Image| apply(e, img, img, 0.5);
    let gentle = mid(&e, &dark).get(0, 0)[0];
    let mut additive = e.clone();
    additive.param_mut("glow_style").unwrap().value = ParamValue::Choice(0);
    assert!(gentle > 0.1 && gentle < mid(&additive, &dark).get(0, 0)[0]);
    e.param_mut("intensity").unwrap().value = ParamValue::Float(100.0);
    assert!(mid(&e, &dark).get(0, 0)[0] > gentle);
    e.param_mut("highlights").unwrap().value = ParamValue::Float(100.0);
    assert_eq!(mid(&e, &dark), dark);
    let spot = paint(W, H, |x, _| if x < 20.0 { [0.5; 4] } else { [0.0; 4] });
    let halo = mid(&e, &spot).get(22, 10);
    assert!(halo[3] > 0.0 && halo[3] < 0.5 && (halo[0] - halo[3]).abs() < 1e-6);
    assert_eq!(mid(&e, &spot).get(W - 1, 10), [0.0; 4]);
    e.param_mut("intensity").unwrap().value = ParamValue::Float(0.0);
    assert!(mean_abs(&apply(&e, &dark, &b, 0.5), &dark.clone().lerp(&b, 0.5)) < 1e-6);
    assert_eq!(apply(&e, &dark, &b, 0.35), dark);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    assert!(mean_abs(&apply(&e, &dark, &b, 0.35), &dark) > 0.01);
}

#[test]
fn glow_screen_never_darkens_hdr_highlights() {
    let mut e = filmcraft_project::find_effect("glow").unwrap().instance();
    for alpha in [1.0, 0.5] {
        let source = Image::filled(28, 18, [2.0 * alpha, 0.2 * alpha, 1.3 * alpha, alpha]);
        for intensity in [0.0, 20.0, 100.0] {
            e.param_mut("intensity").unwrap().value = ParamValue::Float(intensity);
            let pixel = apply(&e, &source, &source, 0.5).get(12, 8);
            let before = source.get(12, 8);
            assert!(pixel[0] >= before[0] && pixel[2] >= before[2], "{pixel:?} vs {before:?}");
            if intensity > 0.0 {
                assert!(pixel[1] > before[1]);
            }
        }
    }
}

#[test]
fn glow_saved_without_style_keeps_the_additive_envelope_and_original_mix() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("glow").unwrap().instance();
    e.params.clear();
    let mut old = e.def().unwrap().instance();
    old.param_mut("glow_style").unwrap().value = ParamValue::Choice(0);
    old.param_mut("intensity").unwrap().value = ParamValue::Float(80.0);
    old.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(40.0);
    for p in [0.2, 0.4, 0.5, 0.7] {
        assert_eq!(apply(&e, &a, &b, p), apply(&old, &a, &b, p));
    }
}

#[test]
fn light_leak_spot_has_its_own_position_strength_and_feather() {
    let grey = Image::filled(W, H, [0.2, 0.2, 0.2, 1.0]);
    let mid = |e: &EffectInstance| apply(e, &grey, &grey, 0.5);
    let mut e = filmcraft_project::find_effect("light_leak").unwrap().instance();
    let at = |i: &Image, x| i.get(x, H / 2)[0];
    let fresh = mid(&e);
    e.param_mut("spot_amount").unwrap().value = ParamValue::Float(0.0);
    let plain = mid(&e);
    assert!(at(&plain, W / 2) > at(&fresh, W / 2));
    assert!(at(&plain, W / 2) > at(&grey, W / 2));
    e.param_mut("spot_amount").unwrap().value = ParamValue::Float(100.0);
    e.param_mut("spot_feather").unwrap().value = ParamValue::Float(0.0);
    assert!(mid(&e) == plain);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(20.0, H as f64 / 2.0));
    e.param_mut("spot_feather").unwrap().value = ParamValue::Float(25.0);
    let narrow = mid(&e);
    e.param_mut("spot_feather").unwrap().value = ParamValue::Float(100.0);
    let wide = mid(&e);
    assert!(at(&narrow, 20) < at(&grey, 20));
    assert!(at(&wide, 42) < at(&narrow, 42));
    assert!(at(&narrow, W / 2) > at(&narrow, 20));
    assert_eq!(wide.get(20, H / 2)[3], 1.0);
    e.param_mut("amount").unwrap().value = ParamValue::Float(0.0);
    assert!(at(&mid(&e), 20) < at(&grey, 20));
}

#[test]
fn light_leak_timing_is_independent_and_saved_instances_keep_the_long_wash() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("light_leak").unwrap().instance();
    let at = |e: &EffectInstance, p| apply(e, &a, &b, p);
    let mut old = e.clone();
    old.params.retain(|key, _| matches!(key.as_str(), "color" | "amount" | "seed"));
    let late = 22.0 / 30.0;
    assert!(mean_abs(&at(&e, late), &b) < mean_abs(&at(&old, late), &b) * 0.5);
    e.param_mut("spot_amount").unwrap().value = ParamValue::Float(0.0);
    e.param_mut("amount").unwrap().value = ParamValue::Float(0.0);
    assert!(at(&e, 0.4) == a);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
    assert!(mean_abs(&at(&e, 0.4), &a) > 0.01);
    let after: EffectInstance = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    for p in [0.3, 0.4, 0.5, 0.75] {
        assert!(at(&after, p) == at(&old, p));
    }
}

#[test]
fn light_sweep_zero_width_is_a_hard_unlit_wipe_even_at_full_feather() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("light_sweep").unwrap().instance();
    for (k, v) in [("sweep_width", 0.0), ("wipe_feather", 100.0), ("intensity", 100.0)] {
        e.param_mut(k).unwrap().value = ParamValue::Float(v);
    }
    let frame = apply(&e, &a, &b, 0.5);
    for y in 0..H {
        for x in 0..W {
            let pixel = frame.get(x, y);
            assert!(pixel == a.get(x, y) || pixel == b.get(x, y), "unexpected light or blend at {x},{y}");
        }
    }
    assert_eq!(frame.get(0, H - 1), b.get(0, H - 1));
    assert_eq!(frame.get(W - 1, 0), a.get(W - 1, 0));

    // The same numeric zero still lights the seam on a saved pixel-width edit.
    e.params.remove("style");
    e.param_mut("width").unwrap().value = ParamValue::Float(0.0);
    assert!(apply(&e, &a, &b, 0.5).get(W / 2, H / 2)[1] > 0.1);
}

#[test]
fn light_sweep_separates_beam_and_feather_and_reverses_without_mirroring() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("light_sweep").unwrap().instance();
    let lit = apply(&e, &a, &b, 0.5);
    e.param_mut("intensity").unwrap().value = ParamValue::Float(0.0);
    let dim = apply(&e, &a, &b, 0.5);
    assert!(lit.get(W / 2, H / 2)[1] > 0.1);
    assert_eq!(dim.get(W / 2, H / 2)[1], 0.);
    assert_eq!(dim.get(0, H / 2), b.get(0, H / 2));
    assert_eq!(dim.get(W - 1, H / 2), a.get(W - 1, H / 2));
    e.param_mut("wipe_feather").unwrap().value = ParamValue::Float(100.0);
    let soft = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&soft, &dim) > 0.01);
    e.param_mut("sweep_width").unwrap().value = ParamValue::Float(15.0);
    let narrow = apply(&e, &a, &b, 0.5);
    assert!(mean_abs(&narrow, &soft) > 0.01);
    e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(true);
    let reversed = apply(&e, &a, &b, 0.5);
    for (f, r) in narrow.px.as_chunks::<4>().0.iter().zip(reversed.px.as_chunks::<4>().0) {
        assert!((f[0] - r[2]).abs() < 1e-5 && (f[2] - r[0]).abs() < 1e-5);
    }
}

#[test]
fn light_sweep_without_style_keeps_the_pixel_width_and_minimum_beam() {
    let (a, b) = (frame_a(), frame_b());
    let mut classic = filmcraft_project::find_effect("light_sweep").unwrap().instance();
    classic.param_mut("style").unwrap().value = ParamValue::Choice(0);
    classic.param_mut("angle").unwrap().value = ParamValue::Float(70.0);
    classic.param_mut("width").unwrap().value = ParamValue::Float(0.0);
    let mut old = classic.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "width" | "color" | "amount"));
    for p in [0.25, 0.5, 0.75] {
        let expected = apply(&classic, &a, &b, p);
        assert_eq!(apply(&old, &a, &b, p).px, expected.px);
        old.param_mut("width").unwrap().value = ParamValue::Float(2.0);
        assert_eq!(apply(&old, &a, &b, p).px, expected.px);
    }
}

#[test]
fn stripe_reverses_the_lanes_and_staggers_them_even_without_cross_motion() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("stripe").unwrap().instance();
    for key in ["lane_angle", "edge_feather", "colorize"] {
        e.param_mut(key).unwrap().value = ParamValue::Float(0.);
    }
    for count in [7, 8] {
        e.param_mut("lanes").unwrap().value = ParamValue::Float(count as f64);
        for rev in [true, false] {
            e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(rev);
            for cross in [true, false] {
                e.param_mut("cross_motion").unwrap().value = ParamValue::Bool(cross);
                let f = apply(&e, &a, &b, 11. / 30.);
                for i in 0..count {
                    let x = (2 * i + 1) * W / (2 * count);
                    let from_top = match (cross, count, rev) {
                        (false, _, _) => rev,
                        (true, 7, true) => i % 2 == 1,
                        _ => i.is_multiple_of(2),
                    };
                    assert_eq!(f.get(x, 3)[2], if from_top { 1. } else { 0. });
                    assert_eq!(f.get(x, H - 4)[2], if from_top { 0. } else { 1. });
                }
            }
        }
    }
    e.param_mut("lanes").unwrap().value = ParamValue::Float(7.);
    for offset in [-100., 100.] {
        e.param_mut("timing_offset").unwrap().value = ParamValue::Float(offset);
        let f = apply(&e, &a, &b, 11. / 30.);
        for i in 0..7 {
            let expected = if (i % 2 == 1) ^ (offset < 0.) { 1. } else { 0. };
            for y in [1, H / 2, H - 2] {
                assert_eq!(f.get((2 * i + 1) * W / 14, y)[2], expected);
            }
        }
    }
}

#[test]
fn stripe_signed_thickness_trades_width_between_neighbors_without_hiding_either() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("stripe").unwrap().instance();
    e.param_mut("lanes").unwrap().value = ParamValue::Float(8.);
    for id in ["lane_angle", "colorize", "edge_feather"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    for reverse in [false, true] {
        e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(reverse);
        for thickness in [-50., 0., 50.] {
            e.param_mut("thickness").unwrap().value = ParamValue::Float(thickness);
            let f = apply(&e, &a, &b, 11. / 30.);
            let incoming = |y| (0..W).filter(|&x| f.get(x, y)[2] == 1.).count();
            let (top, bottom) = (incoming(2), incoming(H - 3));
            assert_eq!(top + bottom, W);
            assert!(top > 0 && bottom > 0);
            if thickness == 0. {
                assert_eq!(top, bottom);
            } else {
                assert_eq!(top > bottom, reverse ^ (thickness < 0.));
            }
        }
    }
}

#[test]
fn stripe_tint_does_not_move_the_reveal() {
    let mut e = filmcraft_project::find_effect("stripe").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    e.param_mut("colorize").unwrap().value = ParamValue::Float(0.);
    let plain = apply(&e, &a, &b, 0.3);
    e.param_mut("colorize").unwrap().value = ParamValue::Float(0.01);
    assert!(mean_abs(&plain, &apply(&e, &a, &b, 0.3)) < 0.0002);
}

#[test]
fn stripe_radial_uses_the_center_and_older_edits_keep_the_stepped_edge() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("stripe").unwrap().instance();
    e.param_mut("style").unwrap().value = ParamValue::Choice(2);
    let mid = apply(&e, &a, &b, 0.5);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(32., 20.));
    assert!(mean_abs(&mid, &apply(&e, &a, &b, 0.5)) > 0.01);
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    e.param_mut("stripes").unwrap().value = ParamValue::Float(5.);
    let mut old = e.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "stripes" | "angle" | "color"));
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&old, &a, &b, p).px, apply(&e, &a, &b, p).px);
    }
}

#[test]
fn solarize_glow_preserves_highlights_from_the_tone_curve_and_the_source() {
    let mut e = filmcraft_project::find_effect("solarize").unwrap().instance();
    e.param_mut("blue_gain").unwrap().value = ParamValue::Float(100.);
    for alpha in [1., 0.5] {
        for (red, p) in [(0.25, 0.5), (5., 0.2)] {
            let source = Image::filled(28, 18, [red * alpha, 0.05 * alpha, 0.25 * alpha, alpha]);
            e.param_mut("glow_amount").unwrap().value = ParamValue::Float(0.);
            let unlit = apply(&e, &source, &source, p).get(12, 8);
            assert!(unlit[0] > alpha);
            for amount in [48., 100.] {
                e.param_mut("glow_amount").unwrap().value = ParamValue::Float(amount);
                let lit = apply(&e, &source, &source, p).get(12, 8);
                assert!(lit[0] >= unlit[0] && lit[2] >= unlit[2], "{lit:?} vs {unlit:?}");
                assert!(lit[1] > unlit[1]);
            }
        }
    }
}

#[test]
fn solarize_separates_tone_from_glow_and_fades_back_to_color() {
    let mut e = filmcraft_project::find_effect("solarize").unwrap().instance();
    let pair = paint(W, H, |x, _| if x < 20. { [0.8, 0.9, 0.8, 1.] } else { [0.12, 0.06, 0.09, 1.] });
    e.param_mut("glow_amount").unwrap().value = ParamValue::Float(0.);
    let toned = apply(&e, &pair, &pair, 0.5);
    let warm = toned.get(30, 10);
    assert!(warm[0] > warm[1] && warm[1] > warm[2]);
    assert!(toned.get(5, 10)[0] < warm[0]);
    e.param_mut("contrast").unwrap().value = ParamValue::Float(0.);
    let low = apply(&e, &pair, &pair, 0.5);
    e.param_mut("contrast").unwrap().value = ParamValue::Float(100.);
    let high = apply(&e, &pair, &pair, 0.5);
    assert!(low.get(5, 10)[0] < low.get(30, 10)[0]);
    assert!(high.get(5, 10)[0] < low.get(5, 10)[0]);
    e.param_mut("blue_gain").unwrap().value = ParamValue::Float(100.);
    assert!(apply(&e, &pair, &pair, 0.5).get(30, 10)[2] > warm[2]);
    e.param_mut("desaturation").unwrap().value = ParamValue::Float(100.);
    for glow in [0., 48.] {
        e.param_mut("glow_amount").unwrap().value = ParamValue::Float(glow);
        let mid = apply(&e, &pair, &pair, 0.5).get(30, 10);
        assert!((mid[0] - mid[1]).abs() < 1e-6 && (mid[1] - mid[2]).abs() < 1e-6);
        let early = apply(&e, &pair, &pair, 0.25).get(30, 10);
        assert!((early[0] - early[1]).abs() > 0.001);
    }
}

#[test]
fn solarize_duration_only_changes_the_mix_and_old_amount_survives() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("solarize").unwrap().instance();
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.);
    assert_eq!(apply(&e, &a, &b, 0.49).px, apply(&e, &a, &a, 0.49).px);
    assert_eq!(apply(&e, &a, &b, 0.5).px, apply(&e, &b, &b, 0.5).px);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.);
    assert_ne!(apply(&e, &a, &b, 0.25).px, apply(&e, &a, &a, 0.25).px);
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    e.param_mut("amount").unwrap().value = ParamValue::Float(27.);
    let mut old = e.clone();
    old.params.retain(|k, _| k == "amount");
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&old, &a, &b, p).px, apply(&e, &a, &b, p).px);
    }
}

#[test]
fn ray_wipe_keeps_the_reveal_at_zero_length() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |_, _| [0., 0., 1., 1.]);
    let mut e = filmcraft_project::find_effect("ray").unwrap().instance();
    for key in ["ray_length", "wipe_feather", "angle"] {
        e.param_mut(key).unwrap().value = ParamValue::Float(0.);
    }
    for reverse in [false, true] {
        e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(reverse);
        for angle in [0., 45.] {
            e.param_mut("angle").unwrap().value = ParamValue::Float(angle);
            let f = apply(&e, &a, &b, 0.5);
            for (x, y, incoming) in [(2, 3, angle == 45.), (W - 3, 3, false), (2, H - 4, true), (W - 3, H - 4, angle == 0.)] {
                assert_eq!(f.get(x, y), if incoming ^ reverse { b.get(x, y) } else { a.get(x, y) });
            }
        }
    }
    e.param_mut("wipe_feather").unwrap().value = ParamValue::Float(50.);
    let mid = apply(&e, &a, &b, 0.5).get(W / 2, H / 2);
    assert!(mid[0] > 0.4 && mid[2] > 0.4 && mid[1] == 0.);
}

#[test]
fn ray_edge_limits_spill_and_missing_style_retains_the_original_mix() {
    let mut e = filmcraft_project::find_effect("ray").unwrap().instance();
    let mark = paint(W, H, |x, y| if (x - 44.).abs() < 4. && (y - 24.).abs() < 4. { [1.; 4] } else { [0., 0., 0., 1.] });
    let sun = apply(&e, &mark, &mark, 0.5);
    e.param_mut("ray_type").unwrap().value = ParamValue::Choice(1);
    let edge = apply(&e, &mark, &mark, 0.5);
    assert!(sun.get(35, 19)[0] > edge.get(35, 19)[0] + 0.01);
    let (a, b) = (frame_a(), frame_b());
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    e.param_mut("length").unwrap().value = ParamValue::Float(12.);
    let mut saved = e.clone();
    saved.params.retain(|k, _| matches!(k.as_str(), "center" | "amount" | "length"));
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&saved, &a, &b, p).px, apply(&e, &a, &b, p).px);
    }
}

#[test]
fn zoom_blur_keeps_motion_streaks_curvature_and_exposure_independent() {
    let a = paint(W, H, |x, _| [x / W as f32, 0., 0., 1.]);
    let b = paint(W, H, |x, _| [0., x / W as f32, 0., 1.]);
    let mut e = filmcraft_project::find_effect("zoom_blur").unwrap().instance();
    for (id, expected) in [("zoom_amount", 50.), ("zoom_direction", 100.), ("vertigo", 40.), ("blur_amount", 75.), ("exposure", 25.)] {
        assert_eq!(e.f64_at(id, Tick::ZERO), expected, "{id}");
    }
    for id in ["blur_amount", "vertigo", "exposure"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    let at = |e: &EffectInstance| apply(e, &a, &b, 0.5).get(88, 36);
    let forward = at(&e);
    e.param_mut("zoom_direction").unwrap().value = ParamValue::Float(0.);
    let neutral = at(&e);
    assert_eq!(neutral, mix(a.get(88, 36), b.get(88, 36), 0.5));
    assert!(forward[0] < neutral[0] && forward[1] > neutral[1]);
    e.param_mut("zoom_direction").unwrap().value = ParamValue::Float(-100.);
    let reverse = at(&e);
    assert!(reverse[0] > neutral[0] && reverse[1] < neutral[1]);
    e.param_mut("zoom_amount").unwrap().value = ParamValue::Float(0.);
    assert_eq!(at(&e), neutral);
    e.param_mut("exposure").unwrap().value = ParamValue::Float(25.);
    assert!(at(&e)[0] > neutral[0]);
    e.param_mut("exposure").unwrap().value = ParamValue::Float(0.);
    e.param_mut("vertigo").unwrap().value = ParamValue::Float(80.);
    let curved = apply(&e, &a, &b, 0.5);
    assert!((curved.get(88, 36)[0] - curved.get(88, 6)[0]).abs() > 0.001);
    e.param_mut("vertigo").unwrap().value = ParamValue::Float(0.);
    e.param_mut("blur_amount").unwrap().value = ParamValue::Float(75.);
    let mark = paint(W, H, |x, _| if (86.0..90.0).contains(&x) { [1.; 4] } else { [0., 0., 0., 1.] });
    let streak = apply(&e, &mark, &mark, 0.5);
    assert!(streak.get(97, 36)[0] > 0. && streak.get(88, 36)[0] < 1.);
    assert_eq!(streak.get(64, 36)[0], 0.);
    e.param_mut("aberration").unwrap().value = ParamValue::Float(100.);
    let fringed = apply(&e, &mark, &mark, 0.5);
    assert_ne!(fringed.get(97, 36)[0], fringed.get(97, 36)[2]);
    e.param_mut("blur_amount").unwrap().value = ParamValue::Float(0.);
    assert_eq!(apply(&e, &mark, &mark, 0.5).px, mark.px);
}

#[test]
fn zoom_blur_borders_reflect_tile_extend_or_reveal_lower_tracks() {
    let a = paint(W, H, |_, _| [1., 0., 0., 1.]);
    let b = paint(W, H, |x, _| [0., x / W as f32, 0., 1.]);
    let mut e = filmcraft_project::find_effect("zoom_blur").unwrap().instance();
    for id in ["vertigo", "blur_amount", "exposure"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    e.param_mut("zoom_amount").unwrap().value = ParamValue::Float(100.);
    let mut edge = |mode| {
        e.param_mut("edge_behavior").unwrap().value = ParamValue::Choice(mode);
        let frame = apply(&e, &a, &b, 0.5);
        assert_eq!(frame.get(64, 36)[3], 1.);
        (frame.get(8, 36), frame.get(16, 36))
    };
    let (left, right) = edge(0);
    assert!(left[1] > right[1]);
    let (left, right) = edge(1);
    assert!(left[1] < right[1]);
    let (left, right) = edge(2);
    assert_eq!(left, right);
    assert_eq!(left[1], b.get(0, 36)[1] * 0.5);
    let transparent = edge(3).0;
    assert_eq!(over([0., 0., 1., 1.], transparent), [0.5, 0., 0.5, 1.]);
}

#[test]
fn zoom_blur_center_sets_the_focus_even_with_zoom_off() {
    let mut e = filmcraft_project::find_effect("zoom_blur").unwrap().instance();
    for id in ["zoom_amount", "vertigo", "exposure"] {
        e.param_mut(id).unwrap().value = ParamValue::Float(0.);
    }
    let a = paint(W, H, |x, _| if (30.0..34.0).contains(&x) { [1.; 4] } else { [0., 0., 0., 1.] });
    let centered = apply(&e, &a, &a, 0.5);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(32., 36.));
    let shifted = apply(&e, &a, &a, 0.5);
    assert!(centered.get(32, 36)[0] < 0.5);
    assert!(shifted.get(32, 36)[0] > 0.99);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(64., 72.));
    assert_eq!(shifted.px, apply_scaled(&e, &a, &a, 0.5, 0.5).px);
}

#[test]
fn zoom_blur_without_style_retains_classic_strength_and_center() {
    let mut e = filmcraft_project::find_effect("zoom_blur").unwrap().instance();
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    e.param_mut("strength").unwrap().value = ParamValue::Float(73.);
    e.param_mut("center").unwrap().value = ParamValue::Vec2(Vec2::new(32., 47.));
    let mut saved = e.clone();
    saved.params.retain(|k, _| matches!(k.as_str(), "strength" | "center"));
    let (a, b) = (frame_a(), frame_b());
    for p in [0.15, 0.5, 0.8] {
        assert_eq!(apply(&e, &a, &b, p).px, apply(&saved, &a, &b, p).px);
    }
}

#[test]
fn radial_blur_turns_each_picture_independently_of_blur_and_exposure() {
    let mut e = filmcraft_project::find_effect("radial_blur").unwrap().instance();
    let a = paint(W, H, |x, y| if (x - 98.).abs() < 4. && (y - 36.).abs() < 4. { [1., 0., 0., 1.] } else { [0., 0., 0., 1.] });
    let b = paint(W, H, |x, y| {
        let v = a.get(x as usize, y as usize);
        [0., v[0], 0., 1.]
    });
    let moment = |img: &Image, ch: usize| img.px.as_chunks::<4>().0.iter().enumerate().map(|(i, c)| ((i / W) as f32 + 0.5 - 36.) * c[ch]).sum::<f32>();
    // Both marks start on the right of centre. A positive moment means clockwise travel.
    e.param_mut("blur_amount").unwrap().value = ParamValue::Float(10.);
    for sign in [1., -1.] {
        e.param_mut("turn_direction").unwrap().value = ParamValue::Float(100. * sign);
        for cross in [false, true] {
            e.param_mut("cross_motion").unwrap().value = ParamValue::Bool(cross);
            let mid = apply(&e, &a, &b, 0.5);
            assert!(moment(&mid, 0) * sign as f32 > 0.);
            assert!(moment(&mid, 1) * sign as f32 * if cross { 1. } else { -1. } > 0.);
        }
    }
    e.param_mut("turn_direction").unwrap().value = ParamValue::Float(0.);
    e.param_mut("exposure").unwrap().value = ParamValue::Float(0.);
    let blurred = apply(&e, &a, &a, 0.5);
    assert_ne!(blurred, a);
    e.param_mut("blur_amount").unwrap().value = ParamValue::Float(0.);
    assert_eq!(apply(&e, &a, &a, 0.5), a);
    assert_eq!(apply(&e, &a, &b, 0.15), a);
    e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.);
    assert_ne!(apply(&e, &a, &b, 0.15), a);
    e.param_mut("exposure").unwrap().value = ParamValue::Float(25.);
    let lifted = apply(&e, &a, &a, 0.5).get(98, 36);
    assert!(lifted[0] > 1.);
    assert_eq!(lifted[3], 1.);
}

#[test]
fn radial_blur_ignores_inactive_variation_and_preserves_saved_angles() {
    let (a, b) = (frame_a(), frame_b());
    let mut e = filmcraft_project::find_effect("radial_blur").unwrap().instance();
    let plain = apply(&e, &a, &b, 0.5);
    e.param_mut("variation").unwrap().value = ParamValue::Float(93.);
    assert_eq!(plain, apply(&e, &a, &b, 0.5));
    e.param_mut("slices").unwrap().value = ParamValue::Float(9.);
    assert_ne!(plain, apply(&e, &a, &b, 0.5));
    e.param_mut("style").unwrap().value = ParamValue::Choice(0);
    e.param_mut("angle").unwrap().value = ParamValue::Float(67.);
    let mut old = e.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "angle" | "center"));
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&e, &a, &b, p), apply(&old, &a, &b, p));
    }
}

#[test]
fn phosphor_follows_the_selected_highlights_instead_of_holding_a_whole_frame() {
    let a = paint(W, H, |x, y| if (x - 32.).abs() < 13. && (y - 36.).abs() < 13. { [1., 1., 1., 1.] } else { [0.05, 0., 0., 1.] });
    let b = paint(W, H, |x, y| if (x - 96.).abs() < 13. && (y - 36.).abs() < 13. { [1., 1., 1., 1.] } else { [0., 0., 0.05, 1.] });
    let mut e = filmcraft_project::find_effect("phosphor").unwrap().instance();
    let mid = apply(&e, &a, &b, 0.5);
    assert_eq!(mid.get(64, 36), b.get(64, 36));
    assert_eq!(mid.get(32, 36), a.get(32, 36));
    assert!(mid.px.as_chunks::<4>().0.iter().any(|c| c[0] > c[1] + 0.1 && c[1] > 0.05), "lit contour");
    for (source, inside) in [(0, [true, false]), (1, [false, true]), (2, [true, true])] {
        e.param_mut("source").unwrap().value = ParamValue::Choice(source);
        for rev in [false, true] {
            e.param_mut("reverse_direction").unwrap().value = ParamValue::Bool(rev);
            let image = apply(&e, &a, &b, 0.5);
            for (x, island) in [(32, inside[0]), (96, inside[1]), (64, false)] {
                let expected = if island != rev { &a } else { &b };
                assert_eq!(image.get(x, 36), expected.get(x, 36), "source {source}, reverse {rev}, x {x}");
            }
        }
    }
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
fn phosphor_saved_without_style_keeps_the_afterglow() {
    let (a, b) = (frame_a(), frame_b());
    let mut classic = filmcraft_project::find_effect("phosphor").unwrap().instance();
    classic.param_mut("style").unwrap().value = ParamValue::Choice(0);
    let mut old = classic.clone();
    old.params.retain(|k, _| matches!(k.as_str(), "color" | "decay"));
    for p in [0.25, 0.5, 0.75] {
        assert_eq!(apply(&classic, &a, &b, p).px, apply(&old, &a, &b, p).px);
    }
}

#[test]
fn lens_blur_gain_selects_blurred_highlights_without_lifting_a_flat_field() {
    let mut e = filmcraft_project::find_effect("lens_blur").unwrap().instance();
    let grey = Image::filled(W, H, [0.216, 0.216, 0.216, 1.0]);
    let bright = Image::filled(W, H, [0.9, 0.9, 0.9, 1.0]);
    let point = paint(W, H, |x, y| {
        let v = if ((x - 64.0) / 9.0).powi(2) + ((y - 36.0) / 6.0).powi(2) < 1.0 { 0.95 } else { 0.0 };
        [v, v, v, 1.0]
    });
    let at = |e: &EffectInstance, src: &Image| apply(e, src, src, 0.5);
    let mut levels = Vec::new();
    for gain in [0.0, 90.0, 100.0] {
        e.param_mut("gain").unwrap().value = ParamValue::Float(gain);
        e.param_mut("radius").unwrap().value = ParamValue::Float(0.0);
        assert!(mean_abs(&at(&e, &point), &point) < 1e-6);
        e.param_mut("radius").unwrap().value = ParamValue::Float(30.0);
        assert!(mean_abs(&at(&e, &grey), &grey) < 1e-6);
        assert!(mean_abs(&at(&e, &bright), &bright) < 1e-5);
        let blur = at(&e, &point);
        assert_eq!(blur.get(0, 0), [0., 0., 0., 1.]);
        levels.push(blur.px.as_chunks::<4>().0.iter().map(|c| c[0]).sum::<f32>());
    }
    assert!(levels[0] > 0.0 && levels[0] < levels[1] && levels[1] < levels[2], "{levels:?}");
    e.param_mut("fringe").unwrap().value = ParamValue::Float(0.);
    let centre = at(&e, &point).get(64, 36)[0];
    e.param_mut("fringe").unwrap().value = ParamValue::Float(100.);
    assert!(at(&e, &point).get(64, 36)[0] < centre);
}

#[test]
fn lens_blur_aperture_rounds_to_a_disc_and_preserves_the_saved_iris() {
    let mut e = filmcraft_project::find_effect("lens_blur").unwrap().instance();
    let (a, b) = (frame_a(), frame_b());
    let at = |e: &EffectInstance| apply(e, &a, &b, 0.5);
    let mut old = e.clone();
    old.params.retain(|id, _| id == "radius");
    let circle = at(&old);
    e.param_mut("gain").unwrap().value = ParamValue::Float(0.);
    e.param_mut("fringe").unwrap().value = ParamValue::Float(0.);
    e.param_mut("edges").unwrap().value = ParamValue::Float(3.);
    e.param_mut("roundness").unwrap().value = ParamValue::Float(0.);
    let triangle = at(&e);
    e.param_mut("rotation").unwrap().value = ParamValue::Float(0.);
    assert!(mean_abs(&at(&e), &triangle) > 0.001);
    e.param_mut("roundness").unwrap().value = ParamValue::Float(100.);
    assert!(at(&e) == circle);
    e.param_mut("edges").unwrap().value = ParamValue::Float(10.);
    assert!(at(&e) == circle);
    e.param_mut("fringe").unwrap().value = ParamValue::Float(100.);
    assert!(mean_abs(&at(&e), &circle) > 0.001);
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
fn chroma_dissolve_retimes_the_sources_independently_of_the_light() {
    let (a, b) = (frame_a(), frame_b());
    for id in ["burn_chroma", "chroma_leak"] {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        let mut old = e.clone();
        old.params.remove("dissolve_duration");
        assert_eq!(e.f64_at("dissolve_duration", Tick::ZERO), 40.0);

        // Change only the opposite shot. Light is still visible outside the dissolve.
        for (p, only) in [(7.0 / 30.0, &a), (22.0 / 30.0, &b)] {
            let single = apply(&old, only, only, p);
            assert_ne!(single, *only, "{id}");
            assert_eq!(apply(&e, &a, &b, p), single, "{id}");
            let mut full = e.clone();
            full.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(100.0);
            assert!(mean_abs(&apply(&full, only, only, p), &single) < 1e-6, "{id}");
            assert!(mean_abs(&apply(&full, &a, &b, p), &single) > 0.01, "{id}");
        }
        assert_eq!(apply(&e, &a, &b, 0.4), apply(&old, &a, &b, 0.4), "{id}");
        e.param_mut("dissolve_duration").unwrap().value = ParamValue::Float(0.0);
        e.param_mut("amount").unwrap().value = ParamValue::Float(0.0);
        assert_eq!(apply(&e, &a, &b, 0.49), a, "{id}");
        assert_eq!(apply(&e, &a, &b, 0.5), b, "{id}");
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
            if pd.id == "border_color"
                && let Some(bw) = base.params.get_mut("border_width")
            {
                bw.value = ParamValue::Float(6.0);
            }
            if d.id == "stripe" {
                match pd.id {
                    "stripes" | "angle" => base.param_mut("style").unwrap().value = ParamValue::Choice(0),
                    "center" => base.param_mut("style").unwrap().value = ParamValue::Choice(2),
                    "reverse_direction" => base.param_mut("lanes").unwrap().value = ParamValue::Float(7.),
                    _ => {}
                }
            }
            if d.id == "zoom_blur" && pd.id == "strength" {
                base.param_mut("style").unwrap().value = ParamValue::Choice(0);
            }
            if d.id == "radial_blur" {
                if pd.id == "angle" {
                    base.param_mut("style").unwrap().value = ParamValue::Choice(0);
                } else if pd.id == "variation" {
                    base.param_mut("slices").unwrap().value = ParamValue::Float(9.);
                }
            }
            if (d.id == "ray" && matches!(pd.id, "amount" | "length")) || (d.id == "solarize" && pd.id == "amount") {
                base.param_mut("style").unwrap().value = ParamValue::Choice(0);
            }
            if d.id == "phosphor" && matches!(pd.id, "color" | "decay") {
                base.param_mut("style").unwrap().value = ParamValue::Choice(0);
            }
            if d.id == "light_sweep" && matches!(pd.id, "width" | "amount") {
                base.param_mut("style").unwrap().value = ParamValue::Choice(0);
            }
            if d.id == "stretch_wipe" && pd.id == "angle" {
                base.param_mut("direction").unwrap().value = ParamValue::Choice(4);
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
            e.params.get_mut("direction").unwrap().value = ParamValue::Choice(dir);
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
    compare_fingerprints(&lines, &want);
}

/// Saved maps and expected fingerprints from FilmCraft a01561b0a4, using the
/// procedural frame_a/frame_b pair. Blessing new defaults must not replace these.
#[test]
fn saved_lights_keep_their_original_fingerprints() {
    use ParamValue::{Color, Float};
    let center = || ParamValue::Vec2(Vec2::new(f64::NAN, f64::NAN));
    let white = || Color([1.; 4]);
    let saved: &[(&str, &[(&str, ParamValue)])] = &[
        ("burn_chroma", &[("amount", Float(80.))]),
        ("chroma_leak", &[("amount", Float(70.)), ("seed", Float(1.))]),
        ("cross_zoom", &[("center", center()), ("strength", Float(60.))]),
        ("directional_blur_transition", &[("angle", Float(90.)), ("blur", Float(160.))]),
        ("flare", &[("color", Color([1., 0.8, 0.55, 1.])), ("amount", Float(80.)), ("angle", Float(20.))]),
        ("flash", &[("color", white()), ("intensity", Float(100.))]),
        ("glow", &[("radius", Float(40.)), ("intensity", Float(80.))]),
        ("lens_blur", &[("radius", Float(30.))]),
        ("light_leak", &[("color", Color([1., 0.55, 0.2, 1.])), ("amount", Float(80.)), ("seed", Float(1.))]),
        ("light_sweep", &[("angle", Float(70.)), ("width", Float(160.)), ("color", Color([1., 0.97, 0.9, 1.])), ("amount", Float(80.))]),
        ("phosphor", &[("color", Color([0.55, 1., 0.6, 1.])), ("decay", Float(50.))]),
        ("radial_blur", &[("center", center()), ("angle", Float(40.))]),
        ("ray", &[("center", center()), ("amount", Float(80.)), ("length", Float(50.))]),
        ("solarize", &[("amount", Float(100.))]),
        ("stripe", &[("stripes", Float(8.)), ("angle", Float(30.)), ("color", white())]),
        ("zoom_blur", &[("center", center()), ("strength", Float(50.))]),
    ];
    let (a, b) = (frame_a(), frame_b());
    let mut lines = Vec::new();
    for &(id, params) in saved {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        e.params = params.iter().map(|(key, value)| ((*key).to_owned(), filmcraft_project::Param::new(value.clone()))).collect();
        for p in [0.25f32, 0.5, 0.75] {
            lines.push(format!("{id} {p:.2} {}", fingerprint(&apply(&e, &a, &b, p))));
        }
    }
    compare_fingerprints(&lines, include_str!("goldens_saved_lights.txt"));
}

fn compare_fingerprints(lines: &[String], want: &str) {
    let want: std::collections::HashMap<(String, String), String> = want
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(((it.next()?.to_string(), it.next()?.to_string()), it.next()?.to_string()))
        })
        .collect();
    let mut bad = Vec::new();
    for l in lines {
        let mut it = l.split_whitespace();
        let (id, p, got) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let Some(exp) = want.get(&(id.to_string(), p.to_string())) else {
            bad.push(format!("{id} {p}: no golden"));
            continue;
        };
        let bytes = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap_or(0) as i32).collect::<Vec<_>>();
        let (g, e) = (bytes(got), bytes(exp));
        let worst = g.iter().zip(&e).map(|(x, y)| (x - y).abs()).max().unwrap_or(255);
        if g.len() != e.len() || worst > 4 {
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

#[test]
fn blur_exposure_is_independent_of_motion_and_preserves_old_edits() {
    let (a, b) = (frame_a(), frame_b());
    let flat = Image::filled(W, H, [0.125, 0.25, 0.0625, 0.5]);
    for (id, motion) in [("cross_zoom", "strength"), ("directional_blur_transition", "blur")] {
        let mut e = filmcraft_project::find_effect(id).unwrap().instance();
        assert_eq!(e.f64_at("exposure", Tick::ZERO), 25.0);
        let mut old = e.clone();
        old.params.remove("exposure");
        assert_eq!(old.f64_at("exposure", Tick::ZERO), 0.0);
        let mut off = e.clone();
        off.param_mut("exposure").unwrap().value = ParamValue::Float(0.0);
        for p in [0.25, 0.5, 0.75] {
            assert_eq!(apply(&old, &a, &b, p), apply(&off, &a, &b, p));
        }

        // Even with no motion, exposure ramps up to the edit and back down, preserving alpha.
        e.param_mut(motion).unwrap().value = ParamValue::Float(0.0);
        let mid = apply(&e, &flat, &flat, 0.5).get(0, 0);
        let early = apply(&e, &flat, &flat, 0.25).get(0, 0);
        assert!(early[0] > 0.125 && mid[0] > early[0]);
        assert_eq!(apply(&e, &flat, &flat, 0.75).get(0, 0), early);
        e.param_mut("exposure").unwrap().value = ParamValue::Float(100.0);
        let high = apply(&e, &flat, &flat, 0.5).get(0, 0);
        assert!(high[0] > mid[0]);
        assert_eq!(high, [0.25, 0.5, 0.125, 0.5]);
        assert_eq!(apply(&e, &a, &b, 0.0), a);
        assert_eq!(apply(&e, &a, &b, 1.0), b);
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
