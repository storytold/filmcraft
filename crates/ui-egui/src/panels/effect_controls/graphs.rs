//! Inline value and velocity graphs for an effect parameter.

use craft::timeline::ui::{Cell, DragEvent, GraphCurve, GraphEditor, GraphKey, GraphLayout, GraphMode, HandleSide, KeyframeId};
use craft::ui::contract::{Bind, Props as _, Show as _};
use craft::ui::display::Text;
use filmcraft_project::{ClipId, EffectInstance, Interpolation, ParamDef, ParamKind, ParamValue, TrackItem};
use filmcraft_time::{TICKS_PER_SECOND, Tick};
use serde_json::{Value, json};

use super::{keys, rows, timeline_time_of};
use crate::{FilmcraftApp, state::KeyframeRef};

fn components(value: &ParamValue) -> Vec<f64> {
    match value {
        ParamValue::Float(v) => vec![*v],
        ParamValue::Vec2(v) => vec![v.x, v.y],
        _ => Vec::new(),
    }
}

/// The colour of a second dimension's curve (the Y of a position); the first dimension keeps the framework's.
const SECOND_CURVE: egui::Color32 = egui::Color32::from_rgb(0x60, 0xc0, 0x80);

fn setter(clip: ClipId, idx: usize, pd: &ParamDef, mask: Option<usize>, time: Tick) -> Value {
    let mut params = json!({"clip": clip.0, "effect": idx, "param": pd.id, "mediaTime": time.0});
    if let Some(mask) = mask {
        params["mask"] = json!(mask);
    }
    params
}

/// Fills one detail cell with the parameter's inline graph or its range labels.
pub(crate) fn show(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    cell: Cell,
    clip: ClipId,
    it: &TrackItem,
    idx: usize,
    e: &EffectInstance,
    mask: Option<usize>,
    pd: &ParamDef,
    speed: bool,
) {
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
    let vals: Vec<Vec<f64>> = (0..=n).map(|i| components(&param.value_at(media(i as f64 / n as f64)))).collect();
    let secs = (duration * rate / TICKS_PER_SECOND as f64 / n as f64).max(1e-9);
    let velocity: Vec<f64> = vals
        .windows(2)
        .map(|w| {
            let d: Vec<f64> = w[0].iter().zip(&w[1]).map(|(a, b)| (b - a) / secs).collect();
            match d.as_slice() {
                [v] => *v,
                _ => d.iter().map(|v| v * v).sum::<f64>().sqrt(),
            }
        })
        .collect();
    let vmax = velocity.iter().filter(|v| v.is_finite()).fold(1e-6_f64, |a, v| a.max(v.abs())) * 1.15;
    let mut range = app.ui.graph_ranges.get(&range_key).copied().unwrap_or_default();
    range.mode = if speed { GraphMode::Speed } else { GraphMode::Value };
    if cell == Cell::DetailList {
        Text::new(if speed { tl!("Velocity") } else { tl!("Value") }).show(ui);
        if speed {
            Text::new(tlf!("{v}/s", v = format!("{vmax:.1}"))).show(ui);
        } else {
            let decimals = if let ParamKind::Float { decimals, .. } = pd.kind { decimals as usize } else { 1 };
            Text::new(format!("{:.*}", decimals, range.high)).show(ui);
            Text::new(format!("{:.*}", decimals, range.low)).show(ui);
        }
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
            velocity.iter().enumerate().filter(|(_, v)| v.is_finite()).map(|(i, v)| (timeline_time_of(it, media((i as f64 + 0.5) / n as f64)), *v)).collect()
        } else {
            vals.iter()
                .enumerate()
                .filter_map(|(i, v)| v.get(dimension).filter(|v| v.is_finite()).map(|v| (timeline_time_of(it, media(i as f64 / n as f64)), *v)))
                .collect()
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
        let mut curve = GraphCurve::new(dimension as u64, pd.label, samples, graph_keys);
        if dimension == 1 {
            curve = curve.color(SECOND_CURVE);
        }
        curves.push(curve);
    }
    let output = GraphEditor::new(crate::i18n::t(pd.label), Bind::bound(&mut range), &curves, &selected)
        .layout(GraphLayout::Inline)
        .automation_key(format!("effectControls.{}.graph", pd.id))
        .show(ui);
    app.ui.graph_ranges.insert(range_key, range);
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
