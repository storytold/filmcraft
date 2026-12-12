use std::borrow::Cow;
use std::ops::RangeInclusive;

use filmcraft_project::{Interpolation, Keyframe, Param, ParamKind, ParamValue, Track, TrackItem, Transition};
use filmcraft_time::{FrameRate, Tick, TimeRange};

/// The same clip geometry feeds the reference compositor and the GPU layer plan.
pub(crate) fn inputs<'a>(track: &'a Track, transition: &Transition, rate: FrameRate) -> [Option<Cow<'a, TrackItem>>; 2] {
    [transition.from, transition.to].map(|id| {
        let item = track.item(id?).filter(|it| it.enabled)?;
        Some(with_motion_handles(track, item, rate))
    })
}

/// Temporal effects can sample both handles, including the hidden half of a dip.
pub(crate) fn motion_handles(track: &Track, item: &TrackItem) -> Option<TimeRange> {
    if track.transitions.is_empty() || !item.effects.iter().any(|e| e.enabled && matches!(e.effect.as_str(), "motion" | "transform") && e.is_animated()) {
        return None;
    }
    let (mut start, mut end) = (item.start, item.end());
    for tr in &track.transitions {
        if tr.duration <= Tick::ZERO {
            continue;
        }
        if tr.to == Some(item.id) {
            start = start.min(tr.start);
        }
        if tr.from == Some(item.id) {
            end = end.max(tr.end());
        }
    }
    (start < item.start || end > item.end()).then(|| TimeRange::from_bounds(start, end))
}

/// Use one curve throughout the clip. Even before a transition begins, Echo and the
/// Transform shutter can request a sample beyond the edit.
pub(crate) fn with_motion_handles<'a>(track: &Track, item: &'a TrackItem, rate: FrameRate) -> Cow<'a, TrackItem> {
    let mut input = Cow::Borrowed(item);
    let Some(span) = motion_handles(track, item) else { return input };
    // A subframe edit may sit between two sequence frame boundaries.
    if span.start < item.start {
        let first_frame = rate.tick_of(rate.frame_at(item.start - Tick(1)) + 1).min(item.end());
        extend(item, &mut input, item.start, first_frame, span.start);
    }
    if span.end() > item.end() {
        let last_frame = rate.tick_of(rate.frame_at(item.end() - Tick(1))).max(item.start);
        extend(item, &mut input, item.end(), last_frame, span.end());
    }
    input
}

fn extend(item: &TrackItem, input: &mut Cow<'_, TrackItem>, edge: Tick, inside: Tick, target: Tick) {
    let (edge, inside, target) = (item.effect_time_at(edge), item.effect_time_at(inside), item.effect_time_at(target));
    if target == edge {
        return; // Hold Filters freezes transform time as well as the picture.
    }
    let edge_keys = edge.min(inside)..=edge.max(inside);
    for (index, fx) in item.effects.iter().enumerate().filter(|(_, fx)| fx.enabled && matches!(fx.effect.as_str(), "motion" | "transform")) {
        for (name, param) in &fx.params {
            if param.keyframes.len() >= 2
                && matches!(name.as_str(), "position" | "anchor" | "rotation" | "scale" | "scale_width" | "scale_height" | "skew" | "skew_axis")
                && let Some(key) = continued_key(param, &edge_keys, target, fx.def().and_then(|def| def.param(name)).map(|p| &p.kind))
                && let Some(p) = input.to_mut().effects[index].param_mut(name)
            {
                p.put_keyframe(key.time, key.value);
            }
        }
    }
}

/// Only extend an outer key on the cut or the last displayed frame. A key in the handle, a
/// move finished earlier in the clip, or a held/eased stop retains its authored timing.
fn continued_key(param: &Param, edge: &RangeInclusive<Tick>, target: Tick, kind: Option<&ParamKind>) -> Option<Keyframe> {
    let (end, near) = match &param.keyframes[..] {
        [first, next, ..] if target < *edge.start() => (first, next),
        [.., prev, last] if target > *edge.end() => (last, prev),
        _ => return None,
    };
    if !edge.contains(&end.time) || end.interp != Interpolation::Linear || end.value == near.value || end.time == near.time {
        return None;
    }
    // Hold jumps to its next key. Bezier and Continuous Bezier flatten both ends of their
    // segment, even if the arriving key is linear (see the temporal easing in Param::value_at).
    if near.time < end.time && matches!(near.interp, Interpolation::Hold | Interpolation::Bezier | Interpolation::ContinuousBezier) {
        return None;
    }
    let mut time = target;
    let delta = (target - end.time).0 as f64;
    let u = delta / (end.time - near.time).0 as f64;
    let value = match (&end.value, &near.value) {
        (ParamValue::Float(a), ParamValue::Float(b)) => {
            let v = a + (a - b) * u;
            if !v.is_finite() {
                return None;
            }
            // Keep the velocity until a slider's hard limit (e.g. zero scale), then hold it.
            let limited = if let Some(ParamKind::Float { min, max, .. }) = kind { v.clamp(*min, *max) } else { v };
            if limited != v {
                time = end.time + Tick((delta * ((limited - a) / (v - a)).clamp(0.0, 1.0)).round() as i64);
                if time == end.time {
                    return None;
                }
            }
            ParamValue::Float(limited)
        }
        (ParamValue::Vec2(a), ParamValue::Vec2(b)) => {
            let v = *a + (*a - *b) * u;
            if !v.x.is_finite() || !v.y.is_finite() {
                return None;
            }
            ParamValue::Vec2(v)
        }
        _ => return None,
    };
    Some(Keyframe::new(time, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_preserves_stops_and_keys_already_in_the_handle() {
        let mut p = Param::new(ParamValue::Float(0.0));
        p.put_keyframe(Tick(0), ParamValue::Float(0.0));
        p.put_keyframe(Tick(10), ParamValue::Float(10.0));
        let beyond = |p: &Param| continued_key(p, &(Tick(9)..=Tick(10)), Tick(20), None);
        assert!(beyond(&p).is_some());
        for interp in [Interpolation::Hold, Interpolation::Bezier] {
            p.keyframes[0].interp = interp;
            assert!(beyond(&p).is_none());
        }
        p.keyframes[0].interp = Interpolation::Linear;
        p.keyframes[1].interp = Interpolation::EaseIn;
        assert!(beyond(&p).is_none());
        p.keyframes[1].interp = Interpolation::Linear;
        for stop in [Tick(7), Tick(12)] {
            p.keyframes[1].time = stop;
            assert!(beyond(&p).is_none());
        }
    }

    #[test]
    fn a_shrinking_scale_reaches_zero_at_its_existing_speed() {
        let mut p = Param::new(ParamValue::Float(100.0));
        p.put_keyframe(Tick(0), ParamValue::Float(100.0));
        p.put_keyframe(Tick(10), ParamValue::Float(50.0));
        let kind = &filmcraft_project::find_effect("motion").unwrap().param("scale").unwrap().kind;
        let key = continued_key(&p, &(Tick(10)..=Tick(10)), Tick(30), Some(kind)).unwrap();
        p.put_keyframe(key.time, key.value);
        assert_eq!(p.f64_at(Tick(10)) - p.f64_at(Tick(15)), p.f64_at(Tick(5)) - p.f64_at(Tick(10)));
        assert_eq!(p.f64_at(Tick(20)), 0.0);
        assert_eq!(p.f64_at(Tick(30)), 0.0);
    }
}
