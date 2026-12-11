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

fn setter(clip: ClipId, idx: usize, pd: &ParamDef, mask: Option<usize>, time: Tick) -> Value {
    let mut params = json!({"clip": clip.0, "effect": idx, "param": pd.id, "mediaTime": time.0});
    if let Some(mask) = mask {
        params["mask"] = json!(mask);
    }
    params
}

/// The velocity between each two samples `secs` apart (in media order): a scalar's slope, or a point's speed. A
/// reversed clip plays the samples backwards, so a scalar's slope flips sign on the timeline; a speed has no direction.
fn velocities(vals: &[Vec<f64>], secs: f64, reverse: bool) -> Vec<f64> {
    let direction = if reverse { -1.0 } else { 1.0 };
    vals.windows(2)
        .map(|w| {
            let (Some(a), Some(b)) = (w.first(), w.get(1)) else { return f64::NAN };
            let d: Vec<f64> = a.iter().zip(b).map(|(a, b)| (b - a) / secs).collect();
            match d.as_slice() {
                [v] => v * direction,
                _ => d.iter().map(|v| v * v).sum::<f64>().sqrt(),
            }
        })
        .collect()
}

/// Fills one detail cell with the parameter's inline graph or its range labels.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, cell: Cell, at: ParamAt<'_>, speed: bool) {
    let ParamAt { clip, it, idx, e, mask, pd } = at;
    let param = match mask {
        Some(m) => e.masks.get(m).and_then(|m| m.param(pd.id)),
        None => e.params.get(pd.id),
    };
    let Some(param) = param else { return };
    let remap_speed = at.is_remap_speed();
    let velocity_graph = speed && !remap_speed;
    let pkey = mask.map_or_else(|| pd.id.to_owned(), |m| format!("mask{m}.{}", pd.id));
    let range_key = format!("{}:{speed}", rows::graph_key(clip, idx, &pkey));
    let n = (ui.available_width() / 2.0).max(8.0) as usize;
    let duration = it.duration.0.max(1) as f64;
    let rate = it.speed.abs().max(1e-6);
    let media = |f: f64| it.source_in + Tick((f * duration * rate) as i64);
    let vals: Vec<Vec<f64>> = (0..=n).map(|i| components(&param.value_at(media(i as f64 / n as f64)))).collect();
    let secs = (duration * rate / TICKS_PER_SECOND as f64 / n as f64).max(1e-9);
    let velocity = velocities(&vals, secs, it.reverse);
    let vmax = velocity.iter().filter(|v| v.is_finite()).fold(1e-6_f64, |a, v| a.max(v.abs())) * 1.15;
    let mut range = app.ui.graph_ranges.get(&range_key).copied().unwrap_or_default();
    range.mode = if velocity_graph { GraphMode::Speed } else { GraphMode::Value };
    if cell == Cell::DetailList {
        // The graph's scale beside it: its name and the legend of its curves, and the ends of its range.
        let scale = if velocity_graph {
            GraphScale::new(tl!("Velocity"), range.mode, tlf!("{v}/s", v = format!("{vmax:.1}")))
        } else {
            let decimals = if let ParamKind::Float { decimals, .. } = pd.kind { decimals as usize } else { 1 };
            let legend = if components(&param.value).len() == 2 { vec![tl!("X").to_owned(), tl!("Y").to_owned()] } else { Vec::new() };
            let (label, unit) = if remap_speed { (tl!("Speed"), "%") } else { (tl!("Value"), "") };
            GraphScale::new(label, range.mode, format!("{:.*}{unit}", decimals, range.high)).low(format!("{:.*}{unit}", decimals, range.low)).legend(legend)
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
    for dimension in 0..if velocity_graph { 1 } else { count } {
        let samples = if velocity_graph {
            velocity.iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| (timeline_time_of(it, media((i as f64 + 0.5) / n as f64)), *v)).collect()
        } else {
            vals.iter()
                .enumerate()
                .filter_map(|(i, v)| v.get(dimension).filter(|v| v.is_finite()).map(|v| (timeline_time_of(it, media(i as f64 / n as f64)), *v)))
                .collect()
        };
        let graph_keys = if velocity_graph {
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
                    let mut g = GraphKey::new(ids[i], at, value, keys::interpolation(key.interp)).key(tail);
                    if dimension == 0 {
                        if !matches!(key.interp, Interpolation::Linear | Interpolation::Hold | Interpolation::EaseOut) {
                            g.in_handle = before.map(|before| (at - Tick(((at - before).0 as f64 * key.in_influence) as i64), value));
                        }
                        if !matches!(key.interp, Interpolation::Linear | Interpolation::Hold | Interpolation::EaseIn) {
                            g.out_handle = after.map(|after| (at + Tick(((after - at).0 as f64 * key.out_influence) as i64), value));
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
    let output = GraphEditor::new(crate::i18n::t(pd.label), Bind::bound(&mut range), &curves, &selected)
        .layout(GraphLayout::Inline)
        .automation_key(format!("effectControls.{}.graph", pd.id))
        .show(ui);
    app.ui.graph_ranges.insert(range_key, range);
    if !velocity_graph {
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
        let mut params = setter(clip, idx, pd, mask, param.keyframes[i].time);
        match moved.side {
            HandleSide::In => params["inInfluence"] = json!(moved.influence),
            HandleSide::Out => params["outInfluence"] = json!(moved.influence),
            _ => return,
        }
        if let Err(error) = app.session.execute("effects.setKeyframe", params) {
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
    use super::velocities;

    #[test]
    fn a_reversed_clip_flips_a_scalars_velocity_and_keeps_a_speed() {
        let rising = vec![vec![0.0], vec![10.0]];
        assert_eq!(velocities(&rising, 1.0, false), vec![10.0]);
        assert_eq!(velocities(&rising, 1.0, true), vec![-10.0], "played backwards, the value falls");
        let point = vec![vec![0.0, 0.0], vec![3.0, 4.0]];
        assert_eq!(velocities(&point, 1.0, true), vec![5.0], "a point's speed stays positive");
    }
}
