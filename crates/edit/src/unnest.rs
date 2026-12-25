//! One Motion in place of two, for a clip that takes the place of the clip that showed its sequence (Flatten
//! Multi-Camera).
//!
//! A picture in a nest is placed twice: its own Motion puts it in the frame of the nested sequence, then the Motion of
//! the clip that shows that sequence puts the frame in the edit's. Each scales, turns and moves, so one Motion can do
//! the same, but not with the numbers of either: Position is in the pixels of the sequence a clip is in, the Anchor
//! Point in those of its own picture, and Scale to Frame Size fits that picture into that sequence.

use filmcraft_project::{EffectInstance, ParamValue, Project, Sequence, SequenceSettings, TrackItem, conformed_size, par_ratio, resolve_auto_points, sane_par};

/// Motion Scale's upper bound (the parameter's range, in %).
const MAX_SCALE: f64 = 10_000.0;

/// Give `it`, a clip of the sequence `nested`, the Motion that puts its picture in `seq` where its own Motion and then
/// `outers`, the one of the clip `outer` that shows `nested` there, put it. `outers` is keyed in the media time of `it`.
///
/// This is exact unless both are animated: the clip then keeps its own animation, seen through `outers` as it is when
/// the clip starts. (Nor can one Motion do what an uneven Scale does to a picture that was turned before.)
pub(crate) fn unnest_motion(project: &Project, (seq, outer): (&Sequence, &TrackItem), nested: &Sequence, it: &mut TrackItem, mut outers: EffectInstance) {
    let Some((size, mut own)) = project.source_size(it.item).zip(it.effect("motion").cloned()) else { return };
    let (nest, frame) = (&nested.settings, &seq.settings);
    let nest_size = (nest.width, nest.height);
    // a graphic has no pixels of its own: it is drawn in those of the nest before and in those of the edit after
    let [par, par_after] = [nest.par, frame.par].map(|of_sequence| project.source_par(it.item).unwrap_or(of_sequence));
    complete(&mut own, nest, size);
    complete(&mut outers, frame, nest_size);
    let (own_fit, outer_fit) = (fit(it.scale_to_frame, nest, size, par), fit(outer.scale_to_frame, frame, nest_size, nest.par));
    it.scale_to_frame |= outer.scale_to_frame;
    let fit_left = own_fit * outer_fit / fit(it.scale_to_frame, frame, size, par_after);

    // the one that is animated stays, and the other one, as it is at the clip's start, is worked into it
    let t = it.effect_time_at(it.start);
    let onward = own.is_animated() || !outers.is_animated();
    let (mut motion, other) = if onward { (own, outers) } else { (outers, own) };
    let (anchor, position, turn) = (other.vec2_at("anchor", t), other.vec2_at("position", t), other.f64_at("rotation", t));
    let kh = other.f64_at("scale", t) / 100.0;
    let kw = if uniform(&other) { kh } else { other.f64_at("scale_width", t) / 100.0 };
    // in square units, so that a turn is one: the widths of a pixel of the picture, of the nest and of the edit
    let [p, n, q, p_after] = [par, nest.par, frame.par, par_after].map(|r| par_ratio(sane_par(r)));
    if onward {
        // the clip's Position goes on through the outer Motion
        map_point(&mut motion, "position", |x, y| {
            let (x, y) = turned((x - anchor.x) * n * kw * outer_fit, (y - anchor.y) * kh * outer_fit, turn);
            (position.x + x / q, position.y + y)
        });
    } else {
        // the outer Anchor Point goes back through the clip's own Motion, into its picture
        map_point(&mut motion, "anchor", |x, y| {
            let (x, y) = turned((x - position.x) * n, y - position.y, -turn);
            (anchor.x + x / (kw * own_fit * p), anchor.y + y / (kh * own_fit))
        });
    }
    let kw = kw * (p / p_after);
    if kw != kh && uniform(&motion) {
        let height = motion.param("scale").cloned();
        motion.params.extend(height.map(|h| ("scale_width".to_string(), h)));
        if let Some(u) = motion.param_mut("uniform_scale") {
            u.value = ParamValue::Bool(false);
        }
    }
    map_number(&mut motion, "scale", |s| (s * kh * fit_left).clamp(0.0, MAX_SCALE));
    map_number(&mut motion, "scale_width", |s| (s * kw * fit_left).clamp(0.0, MAX_SCALE));
    map_number(&mut motion, "rotation", |r| r + turn);
    let flicker = other.f64_at("anti_flicker", t);
    map_number(&mut motion, "anti_flicker", |f| f.max(flicker));
    if let Some(slot) = it.effect_mut("motion") {
        *slot = motion;
    }
}

/// Write out what a Motion leaves to its defaults, for a picture of `size` in a sequence with `settings`. One that is
/// switched off places the picture as a fresh one does.
fn complete(motion: &mut EffectInstance, settings: &SequenceSettings, size: (u32, u32)) {
    let Some(fresh) = motion.def().map(|d| d.instance()) else { return };
    if motion.enabled {
        for (id, param) in fresh.params {
            motion.params.entry(id).or_insert(param);
        }
    } else {
        *motion = fresh;
    }
    resolve_auto_points(motion, (settings.width, settings.height), size);
}

fn uniform(motion: &EffectInstance) -> bool {
    motion.param("uniform_scale").and_then(|p| p.value.as_bool()).unwrap_or(true)
}

/// How much Scale to Frame Size, if `on`, scales a `size` picture of `par` pixels in a sequence with `settings`, as the
/// renderer does.
fn fit(on: bool, settings: &SequenceSettings, size: (u32, u32), par: (u32, u32)) -> f64 {
    let (w, h) = conformed_size(size, par, settings.par);
    if on { (f64::from(settings.width) / w.max(1.0)).min(f64::from(settings.height) / h.max(1.0)) } else { 1.0 }
}

fn turned(x: f64, y: f64, degrees: f64) -> (f64, f64) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    (x * cos - y * sin, x * sin + y * cos)
}

/// The static value and every keyframe of a point through `f`. One that stays where it is keeps its digits, and one
/// that a Scale of 0 % sends nowhere its place.
fn map_point(motion: &mut EffectInstance, id: &str, f: impl Fn(f64, f64) -> (f64, f64)) {
    let Some(point) = motion.param_mut(id) else { return };
    point.map_values(|v| match v {
        ParamValue::Vec2(mut v) => {
            let (x, y) = f(v.x, v.y);
            if x.is_finite() && y.is_finite() && (x - v.x).abs().max((y - v.y).abs()) > 1e-9 {
                (v.x, v.y) = (x, y);
            }
            ParamValue::Vec2(v)
        }
        other => other,
    });
}

/// The static value and every keyframe of a number through `f`.
fn map_number(motion: &mut EffectInstance, id: &str, f: impl Fn(f64) -> f64) {
    let Some(number) = motion.param_mut(id) else { return };
    number.map_values(|v| match v {
        ParamValue::Float(x) => ParamValue::Float(f(x)),
        other => other,
    });
}
