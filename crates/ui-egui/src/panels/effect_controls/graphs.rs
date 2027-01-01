//! Inline value and velocity graphs for an effect parameter.

use craft::timeline::ui::{Cell, DragEvent, GraphCurve, GraphEditor, GraphKey, GraphLayout, GraphMode, GraphRange, GraphScale, HandleSide, KeyframeId};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::runtime::env::Env;
use filmcraft_project::{ClipId, Interpolation, ParamDef, ParamKind, ParamValue};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use super::{ParamAt, keys, rows, timeline_time_of};
use crate::{FilmcraftApp, state::KeyframeRef};

fn components(value: &ParamValue) -> Vec<f64> {
    match value {
        ParamValue::Float(v) => vec![*v],
        ParamValue::Vec2(v) => vec![v.x, v.y],
        _ => Vec::new(),
    }
}

/// Picks the component (`0` for X, `1` for Y) that changes most around keyframe `i`.
/// Falls back to `0` for scalar parameters or when X moves at least as much as Y.
fn active_dim(keyframes: &[filmcraft_project::Keyframe], i: usize) -> usize {
    let cur = components(&keyframes[i].value);
    if cur.len() < 2 {
        return 0;
    }
    let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
    for j in [i.checked_sub(1), (i + 1 < keyframes.len()).then_some(i + 1)].into_iter().flatten() {
        let other = components(&keyframes[j].value);
        dx += other.first().zip(cur.first()).map_or(0.0, |(a, b)| (a - b).abs());
        dy += other.get(1).zip(cur.get(1)).map_or(0.0, |(a, b)| (a - b).abs());
    }
    usize::from(dy > dx)
}

fn setter(clip: ClipId, idx: usize, pd: &ParamDef, mask: Option<usize>, time: Tick) -> Value {
    let mut params = json!({"clip": clip.0, "effect": idx, "param": pd.id, "mediaTime": time.0});
    if let Some(mask) = mask {
        params["mask"] = json!(mask);
    }
    params
}

/// The velocity between each two samples, `secs` apart (in media order): a scalar's slope, or a point's speed. A
/// reversed clip plays the samples backwards, so a scalar's slope flips sign on the timeline; a speed has no direction.
fn velocities(vals: &[Vec<f64>], secs: &[f64], reverse: bool) -> Vec<f64> {
    let direction = if reverse { -1.0 } else { 1.0 };
    vals.windows(2)
        .zip(secs)
        .map(|(w, secs)| {
            let (Some(a), Some(b)) = (w.first(), w.get(1)) else { return f64::NAN };
            let secs = secs.max(1e-9);
            let d: Vec<f64> = a.iter().zip(b).map(|(a, b)| (b - a) / secs).collect();
            match d.as_slice() {
                [v] => v * direction,
                _ => d.iter().map(|v| v * v).sum::<f64>().sqrt(),
            }
        })
        .collect()
}

/// Where a graph samples its clip, as fractions of it: `n` steps over the whole clip, and up to `n` over the part
/// `shown` when that is not all of it, so a zoomed curve is as smooth as a fitted one. Those are no shorter than
/// `frame`, reaching past a part that is shorter: a value that jumps has no speed of its own, and one measured over
/// less than a frame would dwarf the graph.
fn samples_at(n: usize, (from, to): (f64, f64), frame: f64) -> Vec<f64> {
    let (from, to) = (from.clamp(0.0, 1.0), to.clamp(0.0, 1.0));
    let mut at: Vec<f64> = (0..=n).map(|i| i as f64 / n as f64).collect();
    let span = to - from;
    let steps = (n as f64).min((span / frame).floor()).max(1.0);
    let step = (span / steps).max(frame);
    if span > 0.0 && step < 1.0 / n as f64 {
        let start = (from - (step * steps - span) / 2.0).clamp(0.0, (1.0 - step * steps).max(0.0));
        let end = start + step * steps;
        at.retain(|f| *f < start - step || *f > end + step);
        at.extend((0..=steps as usize).map(|i| start + step * i as f64));
        at.sort_by(f64::total_cmp);
    }
    at
}

/// How many steps of `n` to measure a speed in over a whole clip: as [`samples_at`], none shorter than `frame`.
fn speed_steps(n: usize, frame: f64) -> usize {
    n.min((1.0 / frame) as usize).max(1)
}

/// Fills one detail cell with the parameter's inline graph or its range labels.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, cell: Cell, at: ParamAt<'_>, speed: bool) {
    let ParamAt { clip, it, idx, e, mask, pd } = at;
    let param = match mask {
        Some(m) => e.masks.get(m).and_then(|m| m.param(pd.id)),
        None => e.params.get(pd.id),
    };
    let Some(param) = param else { return };
    let pkey = mask.map_or_else(|| pd.id.to_owned(), |m| format!("mask{m}.{}", pd.id));
    let range_key = format!("{}:{speed}", rows::graph_key(clip, idx, &pkey));
    let n = (ui.available_width() / 2.0).max(8.0) as usize;
    let duration = it.duration.0.max(1) as f64;
    let rate = it.speed.abs().max(1e-6);
    let media = |f: f64| it.source_in + Tick((f * duration * rate) as i64);
    let shown = craft::timeline::ui::time_axis(&Env::of(ui).view()).filter(|_| cell == Cell::DetailLane).map_or((0.0, 1.0), |axis| {
        let fraction = |x: f32| (axis.tick_at(x, 0.0) - it.start).0 as f64 / duration;
        let (from, to) = (fraction(0.0), fraction(ui.available_width()));
        if it.reverse { (1.0 - to, 1.0 - from) } else { (from, to) }
    });
    let frame = app.session.sequence_rate().frame_duration().0 as f64 / duration;
    let sampled = samples_at(if speed { speed_steps(n, frame) } else { n }, shown, frame);
    let vals: Vec<Vec<f64>> = sampled.iter().map(|f| components(&param.value_at(media(*f)))).collect();
    let secs: Vec<f64> = sampled.iter().zip(sampled.iter().skip(1)).map(|(a, b)| (b - a) * duration * rate / TICKS_PER_SECOND as f64).collect();
    let velocity = velocities(&vals, &secs, it.reverse);
    let vmax = velocity.iter().filter(|v| v.is_finite()).fold(1e-6_f64, |a, v| a.max(v.abs())) * 1.15;
    let mut range = app.ui.graph_ranges.get(&range_key).copied().unwrap_or_default();
    range.mode = if speed { GraphMode::Speed } else { GraphMode::Value };
    if cell == Cell::DetailList {
        // The graph's scale beside it: its name and the legend of its curves, and the ends of its range.
        let scale = if speed {
            // zooming in finds higher speeds, which the graph has widened to
            let top = app.ui.graph_ranges.get(&range_key).map_or(vmax, |range| range.high.abs().max(range.low.abs()));
            GraphScale::new(tl!("Velocity"), range.mode, tlf!("{v}/s", v = format!("{top:.1}")))
        } else {
            let decimals = if let ParamKind::Float { decimals, .. } = pd.kind { decimals as usize } else { 1 };
            let legend = if components(&param.value).len() == 2 { vec![tl!("X").to_owned(), tl!("Y").to_owned()] } else { Vec::new() };
            GraphScale::new(tl!("Value"), range.mode, format!("{:.*}", decimals, range.high)).low(format!("{:.*}", decimals, range.low)).legend(legend)
        };
        scale.show(ui);
        return;
    }
    if cell != Cell::DetailLane {
        return;
    }

    let refs: Vec<KeyframeRef> =
        param.keyframes.iter().map(|k| KeyframeRef { clip: clip.0, effect: idx, param: pd.id.to_string(), mask, time: k.time }).collect();
    let ids: Vec<KeyframeId> = refs.iter().map(keys::key_id).collect();
    let selected = keys::selection(app);
    let count = components(&param.value).len();
    let mut curves = Vec::new();
    for dimension in 0..if speed { 1 } else { count } {
        let samples = if speed {
            velocity
                .iter()
                .zip(sampled.iter().zip(sampled.iter().skip(1)))
                .filter(|(v, _)| v.is_finite())
                .map(|(v, (a, b))| (timeline_time_of(it, media((a + b) / 2.0)), *v))
                .collect()
        } else {
            vals.iter().zip(&sampled).filter_map(|(v, f)| v.get(dimension).filter(|v| v.is_finite()).map(|v| (timeline_time_of(it, media(*f)), *v))).collect()
        };
        let graph_keys = if speed {
            Vec::new()
        } else {
            param
                .keyframes
                .iter()
                .enumerate()
                .filter_map(|(i, key)| {
                    let value = *components(&key.value).get(dimension)?;
                    if !value.is_finite() {
                        return None;
                    }
                    let at = timeline_time_of(it, key.time);
                    let before = i.checked_sub(1).and_then(|j| param.keyframes.get(j)).map(|k| timeline_time_of(it, k.time));
                    let after = param.keyframes.get(i + 1).map(|k| timeline_time_of(it, k.time));
                    // Keyed by the key's media ticks, and by its dimension where the value has more than one.
                    let tail = match (count, dimension) {
                        (1, _) => key.time.0.to_string(),
                        (_, 0) => format!("{}.x", key.time.0),
                        _ => format!("{}.y", key.time.0),
                    };
                    let graph_interp = match key.interp {
                        Interpolation::Linear | Interpolation::Hold => keys::interpolation(key.interp),
                        _ => keys::interpolation(Interpolation::Bezier),
                    };
                    let mut g = GraphKey::new(ids[i], at, value, graph_interp).key(tail);
                    let handle_dim = active_dim(&param.keyframes, i);
                    if dimension == handle_dim {
                        if !matches!(key.interp, Interpolation::Linear | Interpolation::Hold | Interpolation::EaseOut) {
                            g.in_handle = before.map(|before| {
                                let prev_val =
                                    i.checked_sub(1).and_then(|prev| components(&param.keyframes[prev].value).get(handle_dim).copied()).unwrap_or(value);
                                let handle_y = value - (value - prev_val) * key.in_tangent_y;
                                (at - Tick(((at - before).0 as f64 * key.in_influence) as i64), handle_y)
                            });
                        }
                        if !matches!(key.interp, Interpolation::Linear | Interpolation::Hold | Interpolation::EaseIn) {
                            g.out_handle = after.map(|after| {
                                let next_val = param.keyframes.get(i + 1).and_then(|next| components(&next.value).get(handle_dim).copied()).unwrap_or(value);
                                let handle_y = value + (next_val - value) * key.out_tangent_y;
                                (at + Tick(((after - at).0 as f64 * key.out_influence) as i64), handle_y)
                            });
                        }
                    }
                    Some(g)
                })
                .collect()
        };
        // The curves take the inks of the app's graph scheme (`GraphInks`), and read with the parameter's decimals.
        let mut graph_curve = GraphCurve::new(dimension as u64, pd.label, samples, graph_keys);
        if let ParamKind::Float { decimals, .. } = pd.kind {
            graph_curve = graph_curve.decimals(decimals);
        }
        curves.push(graph_curve);
    }
    // A graph shown for the first time starts at its curves' own range, which it then widens and holds.
    if !app.ui.graph_ranges.contains_key(&range_key) {
        (range.low, range.high) = craft::timeline::ui::auto_range(&curves, range.mode);
    }
    // read before the editor runs: its plot takes the clicks
    let double = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary).then(|| i.pointer.interact_pos()).flatten());
    let output = GraphEditor::new(rows::param_label(pd), Bind::bound(&mut range), &curves, &selected)
        .layout(GraphLayout::Inline)
        .automation_key(format!("effectControls.{}.graph", pd.id))
        .show(ui);
    app.ui.graph_ranges.insert(range_key, range);
    if !speed {
        insert_on_double_click(app, ui, double, &output.response, at, &curves, range);
    }
    if let Some(change) = &output.selection {
        keys::select(app, change, &refs);
    }
    // The selected keys move together in one edit group: one undo step for the gesture.
    if let Some(DragEvent::Commit(moved) | DragEvent::Set(moved)) = &output.keys_moved {
        let mut edits = Vec::new();
        for key in param.keyframes.iter().enumerate().filter(|(i, _)| selected.contains(&ids[*i])).map(|(_, key)| key) {
            let mut values = components(&key.value);
            if let Some(value) = values.get_mut(moved.curve as usize) {
                *value += moved.delta_value;
                if let ParamKind::Float { min, max, .. } = pd.kind {
                    *value = (*value).clamp(min, max);
                }
                let mut params = setter(clip, idx, pd, mask, key.time);
                params["value"] = if values.len() == 1 { json!(values[0]) } else { json!(values) };
                edits.push(params);
            }
        }
        if !edits.is_empty() {
            let result = app.session.edit_group("Keyframe", |session| {
                for params in edits {
                    session.execute("effects.setKeyframe", params)?;
                }
                Ok(())
            });
            if let Err(error) = result {
                app.ui.status = error.to_string();
            }
        }
    }
    if let Some(DragEvent::Commit(moved)) = &output.handle_moved
        && let Some(i) = ids.iter().position(|id| *id == moved.key)
    {
        let dim = active_dim(&param.keyframes, i);
        let mut params = setter(clip, idx, pd, mask, param.keyframes[i].time);
        let cur_val = components(&param.keyframes[i].value).get(dim).copied().unwrap_or(0.0);

        match moved.side {
            HandleSide::In => {
                params["inInfluence"] = json!(moved.influence);
                let in_tangent_y = i
                    .checked_sub(1)
                    .and_then(|prev| components(&param.keyframes[prev].value).get(dim).copied())
                    .map(|prev_val| {
                        let delta = cur_val - prev_val;
                        if delta.abs() > 1e-9 { (cur_val - moved.value) / delta } else { param.keyframes[i].in_tangent_y }
                    })
                    .unwrap_or(0.0);
                params["inTangentY"] = json!(in_tangent_y);
            }
            HandleSide::Out => {
                params["outInfluence"] = json!(moved.influence);
                let out_tangent_y = param
                    .keyframes
                    .get(i + 1)
                    .and_then(|next| components(&next.value).get(dim).copied())
                    .map(|next_val| {
                        let delta = next_val - cur_val;
                        if delta.abs() > 1e-9 { (moved.value - cur_val) / delta } else { param.keyframes[i].out_tangent_y }
                    })
                    .unwrap_or(0.0);
                params["outTangentY"] = json!(out_tangent_y);
            }
            _ => return,
        }

        let cur_interp = param.keyframes[i].interp;
        let will_promote = matches!(
            cur_interp,
            Interpolation::AutoBezier
                | Interpolation::ContinuousBezier
                | Interpolation::EaseIn
                | Interpolation::EaseOut
        );

        let mut next_preserve = None;
        let promote = will_promote.then(|| {
            // Preserve the untouched side of the promoted keyframe if it was previously linear.
            match moved.side {
                HandleSide::In => {
                    let out_was_eased = matches!(
                        cur_interp,
                        Interpolation::AutoBezier
                            | Interpolation::ContinuousBezier
                            | Interpolation::EaseOut
                    );
                    if !out_was_eased {
                        params["outInfluence"] = json!(1.0 / 3.0);
                        params["outTangentY"] = json!(1.0 / 3.0);
                    }
                }
                HandleSide::Out => {
                    let prev_forces_in = i.checked_sub(1).is_some_and(|prev| {
                        matches!(
                            param.keyframes[prev].interp,
                            Interpolation::Bezier | Interpolation::ContinuousBezier
                        )
                    });
                    let in_was_eased = prev_forces_in
                        || matches!(
                            cur_interp,
                            Interpolation::AutoBezier
                                | Interpolation::ContinuousBezier
                                | Interpolation::EaseIn
                        );
                    if !in_was_eased {
                        params["inInfluence"] = json!(1.0 / 3.0);
                        params["inTangentY"] = json!(1.0 / 3.0);
                    }
                }
                _ => {}
            }

            // Promoting `keyframes[i]` to Bezier forces `in_ease = true` on `keyframes[i + 1]`.
            // If that neighbor's incoming side wasn't eased before, pin it to the linear default.
            if let Some(next) = param.keyframes.get(i + 1) {
                let next_in_was_eased = matches!(
                    next.interp,
                    Interpolation::Bezier
                        | Interpolation::AutoBezier
                        | Interpolation::ContinuousBezier
                        | Interpolation::EaseIn
                ) || matches!(cur_interp, Interpolation::ContinuousBezier);
                if !next_in_was_eased {
                    let mut np = setter(clip, idx, pd, mask, next.time);
                    np["inInfluence"] = json!(1.0 / 3.0);
                    np["inTangentY"] = json!(1.0 / 3.0);
                    next_preserve = Some(np);
                }
            }

            let mut ip = setter(clip, idx, pd, mask, param.keyframes[i].time);
            ip["interpolation"] = json!("bezier");
            ip
        });

        let result = app.session.edit_group("Keyframe", |session| {
            session.execute("effects.setKeyframe", params)?;
            if let Some(np) = next_preserve {
                session.execute("effects.setKeyframe", np)?;
            }
            if let Some(ip) = promote {
                session.execute("effects.setInterpolation", ip)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            app.ui.status = error.to_string();
        }
    }
    if let Some(id) = output.context_held
        && let Some(i) = ids.iter().position(|key| *key == id)
    {
        keys::key_menu(app, ui, &output.response, &refs[i], param.keyframes[i].interp);
    }
}

/// A double-click on the value graph's empty plot adds a keyframe there, or sets the one at that frame: on a frame
/// inside the clip, so the keyframe navigator reaches it. A point is one keyframe: the curve nearer the pointer takes
/// the pointer's value, the other coordinate keeps the value sampled at that time.
fn insert_on_double_click(
    app: &mut FilmcraftApp,
    ui: &egui::Ui,
    double: Option<egui::Pos2>,
    response: &egui::Response,
    at: ParamAt<'_>,
    curves: &[GraphCurve],
    range: GraphRange,
) {
    let ParamAt { clip, it, idx, e, mask, pd } = at;
    let plot = response.rect;
    let Some(pos) = double else { return };
    if !plot.contains(pos) || !ui.rect_contains_pointer(plot) {
        return;
    }
    let Some(axis) = craft::timeline::ui::time_axis(&Env::of(ui).view()) else { return };
    // The plot's value scale, as the inline graph draws it: its range widened to its curves.
    let auto = craft::timeline::ui::auto_range(curves, range.mode);
    let (low, high) = (range.low.min(auto.0), range.high.max(auto.1));
    let span = (high - low).max(f64::EPSILON);
    let height = f64::from(plot.height().max(f32::EPSILON));
    let y_of = |v: f64| plot.bottom() - ((v - low) / span * height) as f32;
    let v_of = |y: f32| low + f64::from(plot.bottom() - y) / height * span;
    // A double-click on a key picks the key; only the empty plot adds one.
    let reach = Env::of(ui).hit_reach();
    if curves.iter().flat_map(|c| &c.keys).any(|k| (egui::pos2(axis.x_of(k.time, plot.left()), y_of(k.value)) - pos).length() <= reach) {
        return;
    }
    let rate = app.session.sequence_rate();
    let mut timeline = rate.snap_nearest(axis.tick_at(pos.x, plot.left())).max(it.start);
    if timeline >= it.end() {
        timeline = rate.snap((it.end() - Tick(1)).max(it.start));
    }
    let param = match mask {
        Some(m) => e.masks.get(m).and_then(|m| m.param(pd.id)),
        None => e.params.get(pd.id),
    };
    let Some(param) = param else { return };
    // Sampled where the command stores the keyframe.
    let mut sampled = components(&param.value_at(it.effect_time_at(timeline)));
    let value = match sampled.len() {
        0 | 1 => json!(v_of(pos.y)),
        _ if sampled.iter().all(|v| v.is_finite()) => {
            let nearest = sampled.iter().enumerate().min_by(|(_, a), (_, b)| (y_of(**a) - pos.y).abs().total_cmp(&(y_of(**b) - pos.y).abs())).map(|(i, _)| i);
            if let Some(slot) = nearest.and_then(|i| sampled.get_mut(i)) {
                *slot = v_of(pos.y);
            }
            json!(sampled)
        }
        // An automatic (NaN) coordinate has no JSON form: the keyframe takes the sampled point.
        _ => {
            if !param.keyframes.iter().any(|k| k.time == it.effect_time_at(timeline)) {
                let mut body = json!({"clip": clip.0, "effect": idx, "param": pd.id, "time": timeline.0});
                if let Some(mask) = mask {
                    body["mask"] = json!(mask);
                }
                if let Err(error) = app.session.execute("effects.addKeyframe", body) {
                    app.ui.status = error.to_string();
                }
            }
            return;
        }
    };
    // Insert or update: the value goes through `setParam`'s hard-range check.
    let mut body = json!({"clip": clip.0, "effect": idx, "param": pd.id, "time": timeline.0, "value": value, "keyframe": true});
    if let Some(mask) = mask {
        body["mask"] = json!(mask);
    }
    if let Err(error) = app.session.execute("effects.setParam", body) {
        app.ui.status = error.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::{samples_at, speed_steps, velocities};

    /// Zoomed in, the part shown is sampled as finely as a whole clip is, but never within a frame; the rest keeps its own.
    #[test]
    fn a_zoomed_graph_samples_the_part_it_shows() {
        let whole = samples_at(100, (0.0, 1.0), 1e-9);
        assert_eq!(whole.len(), 101);
        let gaps = |at: &[f64]| at.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
        for (shown, frame) in [((0.5, 0.51), 1e-9), ((0.0, 0.01), 1e-9), ((0.99, 1.0), 1e-9), ((0.5, 0.51), 0.001), ((0.5, 0.5001), 0.001)] {
            let zoomed = samples_at(100, shown, frame);
            let inside = zoomed.iter().filter(|f| (shown.0..=shown.1).contains(*f)).count();
            assert!(inside >= 2 || frame > shown.1 - shown.0, "{shown:?} {frame}: {inside}");
            assert!(zoomed.iter().any(|f| *f <= shown.0) && zoomed.iter().any(|f| *f >= shown.1), "{shown:?} {frame}: samples reach both its ends");
            assert!(frame > 1e-4 || inside >= 100, "{shown:?} {frame}: {inside}");
            assert_eq!((zoomed.first(), zoomed.last()), (Some(&0.0), Some(&1.0)), "{shown:?}");
            let least = ((shown.1 - shown.0) / 100.0).max(frame);
            assert!(gaps(&zoomed) > least * 0.999, "{shown:?} {frame}: no two within a frame, {}", gaps(&zoomed));
        }
    }

    /// A value that jumps (a Hold keyframe) shows no more speed zoomed in than the jump over one frame, however short
    /// the clip, however little of it shows and on whichever side of the jump that is.
    #[test]
    fn zooming_in_does_not_exaggerate_the_speed_of_a_jump() {
        let rate = 24.0;
        for clip in [240.0, 24.0, 23.5, 2.0] {
            let frame = 1.0 / clip;
            let peak = |shown: (f64, f64), jump: f64| {
                let at = samples_at(speed_steps(100, frame), shown, frame);
                let vals: Vec<Vec<f64>> = at.iter().map(|f| vec![if *f < jump { 0.0 } else { 100.0 }]).collect();
                let secs: Vec<f64> = at.windows(2).map(|w| (w[1] - w[0]) * clip / rate).collect();
                velocities(&vals, &secs, false).into_iter().fold(0.0, f64::max)
            };
            let by_frame = 100.0 * rate;
            for jump in [0.002, 0.4, 0.5001, 0.998] {
                let fitted = peak((0.0, 1.0), jump);
                assert!(fitted > 0.0 && fitted <= by_frame * 1.001, "{clip} frames, jump at {jump}: {fitted}");
                for frames in [0.1, 0.5, 1.0, 1.5, 2.5, 20.0] {
                    for before in [-0.05, 0.0, 0.05, 0.5, 1.0, 1.05] {
                        let from = jump - before * frames * frame;
                        let zoomed = peak((from, from + frames * frame), jump);
                        assert!(zoomed <= by_frame * 1.001, "{clip} frames, jump at {jump}, {frames} from {from}: {zoomed}, over {by_frame}");
                        assert!(zoomed > 0.0 || !(0.01..0.99).contains(&before), "{clip} frames, jump at {jump}, {frames} from {from}: it shows");
                    }
                }
            }
        }
    }

    #[test]
    fn a_reversed_clip_flips_a_scalars_velocity_and_keeps_a_speed() {
        let rising = vec![vec![0.0], vec![10.0]];
        assert_eq!(velocities(&rising, &[1.0], false), vec![10.0]);
        assert_eq!(velocities(&rising, &[1.0], true), vec![-10.0], "played backwards, the value falls");
        let point = vec![vec![0.0, 0.0], vec![3.0, 4.0]];
        assert_eq!(velocities(&point, &[1.0], true), vec![5.0], "a point's speed stays positive");
    }
}
